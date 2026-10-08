//! SFTP 接続ダイアログ（#539 Phase 2d、#949）。
//!
//! host / port / user と認証方式（パスワード／秘密鍵ファイル／SSH エージェント）を収集する。
//! `smb_connect_dialog` と同じ `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc` 構成。
//! 認証方式はラジオボタン 3 個で切り替え、対応する入力欄を有効／無効化する（SMB の
//! `set_cred_fields_enabled` パターンの拡張）。
//!
//! 方式の選択に COMBOBOX を使わないのは、システム COMBOBOX がダークテーマへ自動追随せず
//! サブクラス化とテーマ適用が要る（#833）のに対し、`BUTTON` クラスは既存の `WM_CTLCOLORBTN`
//! 経路にそのまま乗るため。

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_DEFPUSHBUTTON,
    ES_AUTOHSCROLL, ES_PASSWORD, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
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

/// BST_CHECKED: チェックされた状態。
const BST_CHECKED: isize = 1;
/// BST_UNCHECKED: チェックされていない状態。
const BST_UNCHECKED: isize = 0;

/// 認証方式ラジオを構築順（＝上から下の並び順）に並べたもの。生成・選択・読み取りで
/// 同じ 1 つの表を使う。
const AUTH_METHODS: [AuthMethod; 3] = [
    AuthMethod::Password,
    AuthMethod::PrivateKey,
    AuthMethod::SshAgent,
];

// コントロール ID
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_USER_LABEL: i32 = 105;
const ID_USER_EDIT: i32 = 106;
const ID_AUTH_LABEL: i32 = 107;
const ID_PASS_LABEL: i32 = 108;
const ID_PASS_EDIT: i32 = 109;
const ID_KEY_LABEL: i32 = 110;
const ID_KEY_EDIT: i32 = 111;
const ID_KEY_BROWSE: i32 = 112;
const ID_PHRASE_LABEL: i32 = 113;
const ID_PHRASE_EDIT: i32 = 114;
const ID_SAVE_CREDS: i32 = 115;
/// 認証方式ラジオ。並び順は [`AUTH_METHODS`] が持ち、選択は 3 個すべてへ `BM_SETCHECK` を
/// 送って行うため、id の連番性には依存しない。
const ID_AUTH_PASSWORD: i32 = 116;
const ID_AUTH_KEY: i32 = 117;
const ID_AUTH_AGENT: i32 = 118;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
const LABEL_WIDTH: i32 = 100;
const EDIT_X: i32 = 130;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;
const BROWSE_WIDTH: i32 = 32;
const KEY_EDIT_WIDTH: i32 = EDIT_WIDTH - BROWSE_WIDTH - 6;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const USER_Y: i32 = 90;
const AUTH_PASSWORD_Y: i32 = 125;
const AUTH_KEY_Y: i32 = 151;
const AUTH_AGENT_Y: i32 = 177;
const PASS_Y: i32 = 211;
const KEY_Y: i32 = 243;
const PHRASE_Y: i32 = 275;
const SAVE_CREDS_Y: i32 = 309;
const BUTTON_Y: i32 = 355;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 20] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_AUTH_LABEL,
    ID_AUTH_PASSWORD,
    ID_AUTH_KEY,
    ID_AUTH_AGENT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_KEY_LABEL,
    ID_KEY_EDIT,
    ID_KEY_BROWSE,
    ID_PHRASE_LABEL,
    ID_PHRASE_EDIT,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// SFTP 接続ダイアログの結果。presentation の接続フローがこれを受けて TOFU プローブ・
/// 資格情報の永続化・FS 解決を行う。
pub struct SftpConnectResult {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// パスワード（`UsernamePassword`）／秘密鍵（`PrivateKey`）／SSH エージェント（`SshAgent`）。
    pub credential: Credential,
    pub save_credentials: bool,
}

/// 認証方式（ラジオボタンの選択）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthMethod {
    Password,
    PrivateKey,
    SshAgent,
}

impl AuthMethod {
    /// 対応するラジオボタンのコントロール ID。
    fn control_id(self) -> i32 {
        match self {
            AuthMethod::Password => ID_AUTH_PASSWORD,
            AuthMethod::PrivateKey => ID_AUTH_KEY,
            AuthMethod::SshAgent => ID_AUTH_AGENT,
        }
    }
}

struct DialogState {
    result: Option<SftpConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_user: String,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（Win32 既定）。
        // 秘密鍵パスやパスフレーズは表示幅より長くなりうるため必須（#985）。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let pass_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        // host / port / user 行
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
            &crate::fl!("sftp-connect-dialog-host"),
        )?;
        text_edit(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("sftp-connect-dialog-port"),
        )?;
        text_edit(
            USER_Y,
            ID_USER_LABEL,
            ID_USER_EDIT,
            &crate::fl!("sftp-connect-dialog-user"),
        )?;

        // 認証方式のラジオ 3 個。2 個目以降だけが群の続きを宣言し、群は直後に作る
        // パスワードラベル（STATIC）で閉じる（`ControlBuilder` の既定。#1697）。
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sftp-connect-dialog-auth-method"))
            .rect(MARGIN_LEFT, AUTH_PASSWORD_Y + 2, LABEL_WIDTH, 20)
            .id(ID_AUTH_LABEL)
            .build()?;
        let radio_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        for (i, (y, ctrl_id, text)) in [
            (
                AUTH_PASSWORD_Y,
                ID_AUTH_PASSWORD,
                crate::fl!("sftp-connect-dialog-auth-password"),
            ),
            (
                AUTH_KEY_Y,
                ID_AUTH_KEY,
                crate::fl!("sftp-connect-dialog-auth-key"),
            ),
            (
                AUTH_AGENT_Y,
                ID_AUTH_AGENT,
                crate::fl!("sftp-connect-dialog-auth-agent"),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .rect(EDIT_X, y, EDIT_WIDTH, EDIT_HEIGHT)
                .id(ctrl_id);
            // Tab で止まるのは群の先頭だけ。中は矢印キーで移る。
            let builder = if i == 0 {
                builder.style(radio_style)
            } else {
                builder.style(radio_style).group_member(GroupMember::Radio)
            };
            builder.build()?;
        }

        // パスワード行（パスワード認証時に有効）
        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .text(&crate::fl!("sftp-connect-dialog-password"))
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

        // 秘密鍵ファイル行（label + edit + 参照ボタン）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sftp-connect-dialog-key-file"))
            .rect(MARGIN_LEFT, KEY_Y + 2, LABEL_WIDTH, 20)
            .id(ID_KEY_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, KEY_Y, KEY_EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_KEY_EDIT)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text("...")
            .style(WS_CHILD | WS_VISIBLE)
            .rect(
                EDIT_X + KEY_EDIT_WIDTH + 6,
                KEY_Y,
                BROWSE_WIDTH,
                EDIT_HEIGHT,
            )
            .id(ID_KEY_BROWSE)
            .build()?;

        // パスフレーズ行（秘密鍵認証時に有効。任意）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sftp-connect-dialog-passphrase"))
            .rect(MARGIN_LEFT, PHRASE_Y + 2, LABEL_WIDTH, 20)
            .id(ID_PHRASE_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(pass_style)
            .rect(EDIT_X, PHRASE_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_PHRASE_EDIT)
            .build()?;

        // 「資格情報を保存する」チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("sftp-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // 接続 / キャンセルボタン
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("sftp-connect-dialog-connect"))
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
        // 初期はパスワード認証。
        Self::select_auth_method(window, AuthMethod::Password);
        Ok(())
    }

    /// 認証方式を選択状態にし、入力欄の有効／無効を追随させる。
    ///
    /// `BS_AUTORADIOBUTTON` 自身の排他制御に頼らず、3 個すべてへ `BM_SETCHECK` を送って
    /// 明示的に 1 つだけを選ぶ（初期選択にも同じ経路を使い、選択状態と表示が食い違わない
    /// ようにする）。
    fn select_auth_method(window: HWND, method: AuthMethod) {
        for candidate in AUTH_METHODS {
            let checked = if candidate == method {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            };
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), candidate.control_id()) {
                    SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(checked as usize)), None);
                }
            }
        }
        Self::set_auth_fields_enabled(window, method);
    }

    /// 認証方式に応じて入力欄を有効／無効化する。SSH エージェントは追加入力を持たないため
    /// パスワード欄・秘密鍵欄の双方が無効になる。
    fn set_auth_fields_enabled(window: HWND, method: AuthMethod) {
        let set = |ctrl_id: i32, enabled: bool| unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = EnableWindow(ctrl, enabled);
            }
        };
        let use_password = method == AuthMethod::Password;
        let use_key = method == AuthMethod::PrivateKey;
        set(ID_PASS_LABEL, use_password);
        set(ID_PASS_EDIT, use_password);
        set(ID_KEY_LABEL, use_key);
        set(ID_KEY_EDIT, use_key);
        set(ID_KEY_BROWSE, use_key);
        set(ID_PHRASE_LABEL, use_key);
        set(ID_PHRASE_EDIT, use_key);
    }

    /// 現在選択されている認証方式を読む。どれも選択されていなければパスワード認証とみなす。
    fn current_auth_method(window: HWND) -> AuthMethod {
        if Self::is_checked(window, ID_AUTH_KEY) {
            AuthMethod::PrivateKey
        } else if Self::is_checked(window, ID_AUTH_AGENT) {
            AuthMethod::SshAgent
        } else {
            AuthMethod::Password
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

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("sftp-connect-dialog-title"), msg);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), focus_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<SftpConnectResult> {
        let input = SftpConnectInput {
            host: Self::get_edit_text(window, ID_HOST_EDIT),
            port: Self::get_edit_text(window, ID_PORT_EDIT),
            user: Self::get_edit_text(window, ID_USER_EDIT),
            auth: Self::current_auth_method(window),
            password: Self::get_edit_text(window, ID_PASS_EDIT),
            key_path: Self::get_edit_text(window, ID_KEY_EDIT),
            passphrase: Self::get_edit_text(window, ID_PHRASE_EDIT),
            save_creds: Self::is_checked(window, ID_SAVE_CREDS),
        };
        match collect_result(input) {
            Ok(result) => Some(result),
            Err(field) => {
                let (ctrl_id, message) = match field {
                    SftpConnectField::Host => (
                        ID_HOST_EDIT,
                        crate::fl!("sftp-connect-dialog-error-empty-host"),
                    ),
                    SftpConnectField::Port => (
                        ID_PORT_EDIT,
                        crate::fl!("sftp-connect-dialog-error-invalid-port"),
                    ),
                    SftpConnectField::User => (
                        ID_USER_EDIT,
                        crate::fl!("sftp-connect-dialog-error-empty-user"),
                    ),
                    SftpConnectField::Key => (
                        ID_KEY_EDIT,
                        crate::fl!("sftp-connect-dialog-error-empty-key"),
                    ),
                    SftpConnectField::Password => (
                        ID_PASS_EDIT,
                        crate::fl!("sftp-connect-dialog-error-empty-password"),
                    ),
                };
                Self::error(window, &message, ctrl_id);
                None
            }
        }
    }
}

/// ダイアログの各欄の生の入力。
struct SftpConnectInput {
    host: String,
    port: String,
    user: String,
    auth: AuthMethod,
    password: String,
    key_path: String,
    passphrase: String,
    save_creds: bool,
}

/// 入力が足りない・不正な欄（判定の順に並べる）。
#[derive(Debug, PartialEq, Eq)]
enum SftpConnectField {
    Host,
    Port,
    User,
    Key,
    Password,
}

/// 入力を検証して接続結果を組む。空・不正の欄があればその欄を返す。
///
/// host / user は前後の空白（タブ・全角空白を含む）を落とした値を入れる（#2510。#2506 の SMB と揃える）。
/// 残すとホスト鍵 TOFU の記録・資格情報の保存・プロファイル・VirtualPath へ空白ごと流れ、
/// 同じ接続先が別エントリになる。鍵ファイルのパスも前後の空白を落とす。参照ボタンが入れる
/// 通常の絶対パスなら、先頭はドライブ名か `\\` で空白は入らず、末尾の空白は Win32 の正規化で
/// 落ちるため同じファイルを指す。相対パスの先頭の空白と `\\?\` パスの末尾の空白は名前の一部に
/// なりうるが、鍵ファイルにその名前を付ける運用は想定しない。
/// password / passphrase は空白も文字の一部なので落とさない。
fn collect_result(input: SftpConnectInput) -> Result<SftpConnectResult, SftpConnectField> {
    let host = input.host.trim();
    if host.is_empty() {
        return Err(SftpConnectField::Host);
    }

    // ポート: 空なら既定 22、非空は u16 として妥当であること。
    let port_raw = input.port.trim();
    let port = if port_raw.is_empty() {
        22
    } else {
        match port_raw.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err(SftpConnectField::Port),
        }
    };

    let user = input.user.trim();
    if user.is_empty() {
        return Err(SftpConnectField::User);
    }

    let credential = match input.auth {
        AuthMethod::PrivateKey => {
            let key_path = input.key_path.trim();
            if key_path.is_empty() {
                return Err(SftpConnectField::Key);
            }
            Credential::PrivateKey {
                username: user.to_string(),
                key_path: PathBuf::from(key_path),
                passphrase: (!input.passphrase.is_empty()).then_some(input.passphrase),
            }
        }
        // エージェント認証は鍵も署名もエージェントが持つため追加入力は無い（#949）。
        AuthMethod::SshAgent => Credential::SshAgent {
            username: user.to_string(),
        },
        AuthMethod::Password => {
            if input.password.is_empty() {
                return Err(SftpConnectField::Password);
            }
            Credential::UsernamePassword {
                username: user.to_string(),
                domain: None,
                password: input.password,
            }
        }
    };

    Ok(SftpConnectResult {
        host: host.to_string(),
        port,
        user: user.to_string(),
        credential,
        save_credentials: input.save_creds,
    })
}

/// 秘密鍵ファイルを選ぶファイルオープンダイアログ。選択したパスを返す（キャンセルは `None`）。
fn browse_key_file(parent: HWND) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    unsafe {
        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SftpConnectDialog: failed to create controls: {}", e);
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
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_AUTH_PASSWORD => Self::select_auth_method(window, AuthMethod::Password),
            ID_AUTH_KEY => Self::select_auth_method(window, AuthMethod::PrivateKey),
            ID_AUTH_AGENT => Self::select_auth_method(window, AuthMethod::SshAgent),
            ID_KEY_BROWSE => {
                if let Some(path) = browse_key_file(window) {
                    Self::set_edit_text(window, ID_KEY_EDIT, &path);
                }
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
            (
                ID_AUTH_LABEL,
                MARGIN_LEFT,
                AUTH_PASSWORD_Y + 2,
                LABEL_WIDTH,
                20,
            ),
            (
                ID_AUTH_PASSWORD,
                EDIT_X,
                AUTH_PASSWORD_Y,
                EDIT_WIDTH,
                EDIT_HEIGHT,
            ),
            (ID_AUTH_KEY, EDIT_X, AUTH_KEY_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_AUTH_AGENT, EDIT_X, AUTH_AGENT_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PASS_LABEL, MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_KEY_LABEL, MARGIN_LEFT, KEY_Y + 2, LABEL_WIDTH, 20),
            (ID_KEY_EDIT, EDIT_X, KEY_Y, KEY_EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_KEY_BROWSE,
                EDIT_X + KEY_EDIT_WIDTH + 6,
                KEY_Y,
                BROWSE_WIDTH,
                EDIT_HEIGHT,
            ),
            (ID_PHRASE_LABEL, MARGIN_LEFT, PHRASE_Y + 2, LABEL_WIDTH, 20),
            (ID_PHRASE_EDIT, EDIT_X, PHRASE_Y, EDIT_WIDTH, EDIT_HEIGHT),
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

pub struct SftpConnectDialog;

impl SftpConnectDialog {
    /// モーダルダイアログを表示する。接続が押されて検証に成功すれば `Some(result)`。
    /// `initial_*` を指定するとフィールドの初期値になる（アドレスバー `sftp://user@host:port` から
    /// フォールバックで開く場合など）。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
    ) -> Option<SftpConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or(22),
            initial_user: initial_user.unwrap_or("").to_string(),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("sftp-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSftpConnectDialog"),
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
                log::error!("SftpConnectDialog: failed to create window: {}", e);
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

    fn input() -> SftpConnectInput {
        SftpConnectInput {
            host: "example.com".into(),
            port: "2222".into(),
            user: "alice".into(),
            auth: AuthMethod::Password,
            password: "pw".into(),
            key_path: "C:\\keys\\id".into(),
            passphrase: "".into(),
            save_creds: true,
        }
    }

    /// collect_result(): host / user の前後の空白（タブ・全角空白を含む）を落とす（#2510）
    #[test]
    fn collect_result_trims_host_and_user() {
        let got = collect_result(SftpConnectInput {
            host: " \texample.com\u{3000}".into(),
            user: "  alice ".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.host, "example.com");
        assert_eq!(got.user, "alice");
        assert_eq!(
            got.credential,
            Credential::UsernamePassword {
                username: "alice".into(),
                domain: None,
                password: "pw".into(),
            }
        );
        assert_eq!(got.port, 2222);
        assert!(got.save_credentials);
    }

    /// collect_result(): password / passphrase の空白は文字の一部なので落とさない
    #[test]
    fn collect_result_keeps_password_whitespace() {
        let got = collect_result(SftpConnectInput {
            password: " p w ".into(),
            ..input()
        })
        .unwrap();
        let Credential::UsernamePassword { password, .. } = got.credential else {
            panic!("unexpected credential");
        };
        assert_eq!(password, " p w ");

        let got = collect_result(SftpConnectInput {
            auth: AuthMethod::PrivateKey,
            passphrase: " ph rase ".into(),
            ..input()
        })
        .unwrap();
        let Credential::PrivateKey { passphrase, .. } = got.credential else {
            panic!("unexpected credential");
        };
        assert_eq!(passphrase.as_deref(), Some(" ph rase "));
    }

    /// collect_result(): 空白だけの host / 不正なポート / 空白だけの user / 空白だけの鍵パス / 空の password は、その欄を返す
    #[test]
    fn collect_result_rejects_blank_fields_in_order() {
        let err = |i: SftpConnectInput| collect_result(i).err();
        assert_eq!(
            err(SftpConnectInput {
                host: " \u{3000}".into(),
                port: "abc".into(),
                user: "".into(),
                password: "".into(),
                ..input()
            }),
            Some(SftpConnectField::Host)
        );
        for port in ["0", "abc", "70000"] {
            assert_eq!(
                err(SftpConnectInput {
                    port: port.into(),
                    user: "".into(),
                    password: "".into(),
                    ..input()
                }),
                Some(SftpConnectField::Port),
                "port {port:?}"
            );
        }
        assert_eq!(
            err(SftpConnectInput {
                user: " \t".into(),
                password: "".into(),
                ..input()
            }),
            Some(SftpConnectField::User)
        );
        assert_eq!(
            err(SftpConnectInput {
                password: "".into(),
                ..input()
            }),
            Some(SftpConnectField::Password)
        );
        assert_eq!(
            err(SftpConnectInput {
                auth: AuthMethod::PrivateKey,
                key_path: " \u{3000}".into(),
                ..input()
            }),
            Some(SftpConnectField::Key)
        );
    }

    /// collect_result(): 鍵パスの前後の空白を落とし、passphrase が空なら None
    #[test]
    fn collect_result_trims_key_path() {
        let got = collect_result(SftpConnectInput {
            auth: AuthMethod::PrivateKey,
            key_path: "  C:\\keys\\id_ed25519 ".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(
            got.credential,
            Credential::PrivateKey {
                username: "alice".into(),
                key_path: PathBuf::from("C:\\keys\\id_ed25519"),
                passphrase: None,
            }
        );
    }

    /// collect_result(): SSH エージェントは password / 鍵パスが空でも通り、username は trim 後
    #[test]
    fn collect_result_agent_needs_no_secret() {
        let got = collect_result(SftpConnectInput {
            auth: AuthMethod::SshAgent,
            user: " alice ".into(),
            password: "".into(),
            key_path: "".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(
            got.credential,
            Credential::SshAgent {
                username: "alice".into()
            }
        );
    }

    /// collect_result(): port 欄が空白だけなら既定の 22
    #[test]
    fn collect_result_default_port() {
        let got = collect_result(SftpConnectInput {
            port: " \u{3000}".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.port, 22);
    }
}
