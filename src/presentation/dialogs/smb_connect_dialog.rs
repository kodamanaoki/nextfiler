use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};

/// BST_CHECKED: チェックされた状態
const BST_CHECKED: isize = 1;
use windows::core::w;

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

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

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
const MARGIN_LEFT_CRED: i32 = 40; // 認証情報ラベルのインデント
const LABEL_WIDTH: i32 = 100;
const EDIT_X: i32 = 130;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X; // 258: エディット右端 = ボタン右端
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT; // 368
const SERVER_Y: i32 = 20;
const SHARE_Y: i32 = 55;
const USE_CREDS_Y: i32 = 90;
const USER_Y: i32 = 124; // USE_CREDS_Y(90) + EDIT_HEIGHT(22) + 12
const PASS_Y: i32 = 156; // USER_Y(124) + EDIT_HEIGHT(22) + 10
const DOMAIN_Y: i32 = 188; // PASS_Y(156) + EDIT_HEIGHT(22) + 10
const SAVE_CREDS_Y: i32 = 222; // DOMAIN_Y(188) + EDIT_HEIGHT(22) + 12
const BUTTON_Y: i32 = 268; // SAVE_CREDS_Y(222) + EDIT_HEIGHT(22) + 12 + BUTTON_AREA_TOP_MARGIN(12)
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN; // 256
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 310

const ALL_CONTROL_IDS: [i32; 14] = [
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

pub use crate::application::smb_connection_service::SmbConnectResult;
use crate::domain::connection_profile::ConnectionProfile;

/// 接続ダイアログへ渡す初期値。パスワードは持たない（再入力させる）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbConnectInitial {
    pub server: String,
    pub share: String,
    pub username: Option<String>,
    pub domain: Option<String>,
    /// 「資格情報を保存する」の初期チェック。利用者が保存を選んでいた接続を、再入力のついでに
    /// 既定値で「保存しない」へ黙って変えないため（保存しない接続は古い資格情報が消える, #2480）。
    pub save_credentials: bool,
}

impl SmbConnectInitial {
    /// 保存済みプロファイルから初期値を組む（［再接続］が認証で失敗した後の再入力用）。
    /// `has_saved_credential` はその接続先に資格情報が保存されているか。
    pub fn from_profile(p: &ConnectionProfile, has_saved_credential: bool) -> Self {
        Self {
            server: p.host.clone(),
            share: p.path.clone().unwrap_or_default(),
            username: p.username.clone(),
            domain: p.domain.clone(),
            save_credentials: has_saved_credential,
        }
    }

    /// 直前の入力結果から初期値を組む（認証失敗後の再入力用）。
    pub fn from_result(r: &SmbConnectResult) -> Self {
        let (username, domain) = match &r.credential {
            Some(Credential::UsernamePassword {
                username, domain, ..
            }) => (Some(username.clone()), domain.clone()),
            _ => (None, None),
        };
        Self {
            server: r.server.clone(),
            share: r.share.clone(),
            username,
            domain,
            save_credentials: r.save_credentials,
        }
    }

    /// ダイアログから送った接続が `e` で失敗したとき、ダイアログを開き直すならその初期値
    /// （書き換えた server / share と username / domain・「保存する」を引き継ぐ）。`None` なら閉じる。
    ///
    /// 分類は UNC の自動接続と同じ [`needs_connect_dialog`]（認証系に加え 67 / 1244 / 31, #2503）。
    /// ダイアログから送った入力は利用者がその場で直せるので、共有名の誤りでも開き直す。
    /// 保存済みの接続先への［再接続］ボタンそのものの失敗は、ここでなく `is_smb_auth_failure` で分ける。
    ///
    /// [`needs_connect_dialog`]: crate::application::smb_connection_service::needs_connect_dialog
    pub fn retry_after(e: &AppError, r: &SmbConnectResult) -> Option<Self> {
        crate::application::smb_connection_service::needs_connect_dialog(e)
            .then(|| Self::from_result(r))
    }
}

struct DialogState {
    result: Option<SmbConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial: SmbConnectInitial,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（Win32 既定）。
        // サーバー名や共有名、ユーザー名は表示幅より長くなりうるため必須（#985）。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        // サーバー行
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-server"))
            .rect(MARGIN_LEFT, SERVER_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SERVER_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, SERVER_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SERVER_EDIT)
            .build()?;

        // 共有名行
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-share"))
            .rect(MARGIN_LEFT, SHARE_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SHARE_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, SHARE_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SHARE_EDIT)
            .build()?;

        // 「認証情報を指定する」チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-use-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, USE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_USE_CREDS)
            .build()?;

        // 認証情報フィールド — 初期状態は無効
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-username"))
            .rect(MARGIN_LEFT_CRED, USER_Y + 2, 80, 20)
            .id(ID_USER_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_USER_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-password"))
            .rect(MARGIN_LEFT_CRED, PASS_Y + 2, 80, 20)
            .id(ID_PASS_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style | WINDOW_STYLE(ES_PASSWORD as u32))
            .rect(EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_PASS_EDIT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("smb-connect-dialog-domain"))
            .rect(MARGIN_LEFT_CRED, DOMAIN_Y + 2, 80, 20)
            .id(ID_DOMAIN_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, DOMAIN_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_DOMAIN_EDIT)
            .build()?;

        // 「認証情報を保存する」チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // 接続ボタン / キャンセルボタン（右端マージン 12px に揃える）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_connect, x_cancel) = (btn_xs[0], btn_xs[1]);

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("smb-connect-dialog-connect"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(x_connect, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CONNECT)
            .build()?;

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // ボタン帯の 2 個目。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(x_cancel, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        // フォント適用
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);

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

    fn set_edit_text(window: HWND, ctrl_id: i32, text: &str) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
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
        let input = SmbConnectInput {
            server: Self::get_edit_text(window, ID_SERVER_EDIT),
            share: Self::get_edit_text(window, ID_SHARE_EDIT),
            use_creds: Self::is_checked(window, ID_USE_CREDS),
            username: Self::get_edit_text(window, ID_USER_EDIT),
            password: Self::get_edit_text(window, ID_PASS_EDIT),
            domain: Self::get_edit_text(window, ID_DOMAIN_EDIT),
            save_creds: Self::is_checked(window, ID_SAVE_CREDS),
        };
        match collect_result(input) {
            Ok(result) => Some(result),
            Err(field) => {
                let (ctrl_id, message) = match field {
                    SmbConnectField::Server => (
                        ID_SERVER_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-server"),
                    ),
                    SmbConnectField::Share => (
                        ID_SHARE_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-share"),
                    ),
                    SmbConnectField::Username => (
                        ID_USER_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-username"),
                    ),
                    SmbConnectField::Password => (
                        ID_PASS_EDIT,
                        crate::fl!("smb-connect-dialog-error-empty-password"),
                    ),
                };
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &message,
                );
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                        let _ = SetFocus(Some(ctrl));
                    }
                }
                None
            }
        }
    }
}

/// ダイアログの各欄の生の入力。
struct SmbConnectInput {
    server: String,
    share: String,
    use_creds: bool,
    username: String,
    password: String,
    domain: String,
    save_creds: bool,
}

/// 入力が足りない欄（判定の順に並べる）。
#[derive(Debug, PartialEq, Eq)]
enum SmbConnectField {
    Server,
    Share,
    Username,
    Password,
}

/// 入力を検証して接続結果を組む。空の欄があればその欄を返す。
///
/// server / share / username / domain は前後の空白（タブ・全角空白を含む）を落とした値を入れる。
/// 残すと UNC・`connections/smb.json` のプロファイル・資格情報の .dat のキー・接続後の移動先の判定
/// （`smb_connect_target`）へ空白ごと流れ、同じ共有が別の接続先になる（#2506。アドレスバーで
/// 場所として解決する値の前後の空白を落とす #1894 と揃える）。password は空白も文字の一部なので落とさない。
fn collect_result(input: SmbConnectInput) -> Result<SmbConnectResult, SmbConnectField> {
    let server = input.server.trim();
    if server.is_empty() {
        return Err(SmbConnectField::Server);
    }
    let share = input.share.trim();
    if share.is_empty() {
        return Err(SmbConnectField::Share);
    }

    let credential = if input.use_creds {
        let username = input.username.trim();
        if username.is_empty() {
            return Err(SmbConnectField::Username);
        }
        if input.password.is_empty() {
            return Err(SmbConnectField::Password);
        }
        let domain = input.domain.trim();
        Some(Credential::UsernamePassword {
            username: username.to_string(),
            domain: (!domain.is_empty()).then(|| domain.to_string()),
            password: input.password,
        })
    } else {
        None
    };

    Ok(SmbConnectResult {
        server: server.to_string(),
        share: share.to_string(),
        credential,
        save_credentials: input.use_creds && input.save_creds,
    })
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
        if !self.initial.server.is_empty() {
            Self::set_edit_text(window, ID_SERVER_EDIT, &self.initial.server);
        }
        if !self.initial.share.is_empty() {
            Self::set_edit_text(window, ID_SHARE_EDIT, &self.initial.share);
        }
        // username があれば認証情報欄を開いて埋め、パスワードへフォーカスする。
        // パスワードは常に空で再入力させる。「保存する」は初期値（保存済みだったか）に従う。
        if let Some(username) = &self.initial.username {
            let mut checks = vec![ID_USE_CREDS];
            if self.initial.save_credentials {
                checks.push(ID_SAVE_CREDS);
            }
            for id in checks {
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                        SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(BST_CHECKED as usize)), None);
                    }
                }
            }
            Self::set_cred_fields_enabled(window, true);
            Self::set_edit_text(window, ID_USER_EDIT, username);
            if let Some(domain) = &self.initial.domain {
                Self::set_edit_text(window, ID_DOMAIN_EDIT, domain);
            }
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), ID_PASS_EDIT) {
                    let _ = SetFocus(Some(ctrl));
                }
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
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

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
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

        // 全子コントロールを新しい DPI に合わせて再配置する
        let dpi = new_dpi;
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_connect, x_cancel) = (btn_xs[0], btn_xs[1]);

        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_SERVER_LABEL, MARGIN_LEFT, SERVER_Y + 2, LABEL_WIDTH, 20),
            (ID_SERVER_EDIT, EDIT_X, SERVER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_SHARE_LABEL, MARGIN_LEFT, SHARE_Y + 2, LABEL_WIDTH, 20),
            (ID_SHARE_EDIT, EDIT_X, SHARE_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_USE_CREDS,
                MARGIN_LEFT,
                USE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
            (ID_USER_LABEL, MARGIN_LEFT_CRED, USER_Y + 2, 80, 20),
            (ID_USER_EDIT, EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PASS_LABEL, MARGIN_LEFT_CRED, PASS_Y + 2, 80, 20),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_DOMAIN_LABEL, MARGIN_LEFT_CRED, DOMAIN_Y + 2, 80, 20),
            (ID_DOMAIN_EDIT, EDIT_X, DOMAIN_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (
                ID_SAVE_CREDS,
                MARGIN_LEFT,
                SAVE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
        ];

        unsafe {
            for &(id, x, y, w, h) in controls {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(w, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            // ボタンは calc_right_aligned_buttons の値を使う
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_CONNECT) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_connect,
                    s(BUTTON_Y, dpi),
                    s(96, dpi),
                    s(30, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_CANCEL_BTN) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    s(BUTTON_Y, dpi),
                    s(96, dpi),
                    s(30, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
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

pub struct SmbConnectDialog;

impl SmbConnectDialog {
    /// モーダルダイアログを表示する。
    /// OKが押されて検証に成功すれば `Some(result)`、それ以外は `None`。
    /// `initial` の各フィールドが対応する入力欄の初期値になる。`username` が `Some` なら
    /// 認証情報欄を開いて埋め、パスワード欄へフォーカスする（パスワードは常に空）。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial: &SmbConnectInitial,
    ) -> Option<SmbConnectResult> {
        // 親ウィンドウのDPIを取得し、コントロールとウィンドウサイズをスケーリングする
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial: initial.clone(),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("smb-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSmbConnectDialog"),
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
                log::error!("SmbConnectDialog: failed to create window: {}", e);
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

    fn profile(username: Option<&str>, domain: Option<&str>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "smb".to_string(),
            host: "srv".to_string(),
            port: None,
            path: Some("share".to_string()),
            username: username.map(str::to_string),
            domain: domain.map(str::to_string),
            display_name: None,
            credential_kind: None,
        }
    }

    /// プロファイルの server / share / username / domain をそのまま写す。資格情報なしなら None
    #[test]
    fn smb_connect_initial_from_profile_copies_identity() {
        let got = SmbConnectInitial::from_profile(&profile(Some("alice"), Some("CORP")), true);
        assert_eq!(
            got,
            SmbConnectInitial {
                server: "srv".into(),
                share: "share".into(),
                username: Some("alice".into()),
                domain: Some("CORP".into()),
                save_credentials: true,
            }
        );

        let anon = SmbConnectInitial::from_profile(&profile(None, None), false);
        assert!(!anon.save_credentials);
        assert_eq!(anon.username, None);
        assert_eq!(anon.domain, None);
        assert_eq!(anon.server, "srv");
        assert_eq!(anon.share, "share");
    }

    /// 入力結果からは認証情報の username / domain と「保存する」を引き継ぐ（パスワードは持たない）
    #[test]
    fn smb_connect_initial_from_result_copies_username_and_domain() {
        let r = SmbConnectResult {
            server: "srv".into(),
            share: "share".into(),
            credential: Some(Credential::UsernamePassword {
                username: "bob".into(),
                domain: Some("D".into()),
                password: "pw".into(),
            }),
            save_credentials: true,
        };
        let got = SmbConnectInitial::from_result(&r);
        assert_eq!(got.username.as_deref(), Some("bob"));
        assert_eq!(got.domain.as_deref(), Some("D"));
        assert!(got.save_credentials);

        let anon = SmbConnectResult {
            credential: None,
            save_credentials: false,
            ..r
        };
        let anon = SmbConnectInitial::from_result(&anon);
        assert_eq!(anon.username, None);
        assert!(!anon.save_credentials);
    }

    fn conn(code: Option<u32>) -> AppError {
        AppError::SmbConnectionError {
            message: "m".into(),
            win32_code: code,
        }
    }

    /// 書き換えた後の入力（最初に渡された値ではない）
    fn edited_result() -> SmbConnectResult {
        SmbConnectResult {
            server: "srv2".into(),
            share: "typo2".into(),
            credential: Some(Credential::UsernamePassword {
                username: "carol".into(),
                domain: Some("D".into()),
                password: "pw".into(),
            }),
            save_credentials: true,
        }
    }

    /// retry_after(): 認証系に加え共有名の誤り（67 / 1244）と直前の失敗の残り（31）でも開き直し、
    /// 初期値は書き換えた後の入力（#2503）
    #[test]
    fn retry_after_reopens_on_dialog_failures_with_edited_input() {
        let r = edited_result();
        let expected = SmbConnectInitial {
            server: "srv2".into(),
            share: "typo2".into(),
            username: Some("carol".into()),
            domain: Some("D".into()),
            save_credentials: true,
        };
        for code in [5, 31, 67, 1244] {
            assert_eq!(
                SmbConnectInitial::retry_after(&conn(Some(code)), &r),
                Some(expected.clone()),
                "{code}"
            );
        }
        assert_eq!(
            SmbConnectInitial::retry_after(&AppError::SmbAuthError { server: "s".into() }, &r),
            Some(expected)
        );
    }

    fn input() -> SmbConnectInput {
        SmbConnectInput {
            server: "srv".into(),
            share: "share".into(),
            use_creds: true,
            username: "user".into(),
            password: "pw".into(),
            domain: "dom".into(),
            save_creds: true,
        }
    }

    /// collect_result(): server / share / username / domain の前後の空白（タブ・全角空白を含む）を落とす（#2506）
    #[test]
    fn collect_result_trims_server_share_username_domain() {
        let got = collect_result(SmbConnectInput {
            server: " srv\t".into(),
            share: "\u{3000}share ".into(),
            username: "  user ".into(),
            domain: "\tdom\u{3000}".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.server, "srv");
        assert_eq!(got.share, "share");
        assert_eq!(
            got.credential,
            Some(Credential::UsernamePassword {
                username: "user".into(),
                domain: Some("dom".into()),
                password: "pw".into(),
            })
        );
        assert!(got.save_credentials);
    }

    /// collect_result(): password の空白は文字の一部なので落とさない
    #[test]
    fn collect_result_keeps_password_whitespace() {
        let got = collect_result(SmbConnectInput {
            password: " pa ss ".into(),
            ..input()
        })
        .unwrap();
        let Some(Credential::UsernamePassword { password, .. }) = got.credential else {
            panic!("credential missing");
        };
        assert_eq!(password, " pa ss ");
    }

    /// collect_result(): 空白だけの domain は指定なし
    #[test]
    fn collect_result_blank_domain_is_none() {
        let got = collect_result(SmbConnectInput {
            domain: " \u{3000} ".into(),
            ..input()
        })
        .unwrap();
        let Some(Credential::UsernamePassword { domain, .. }) = got.credential else {
            panic!("credential missing");
        };
        assert_eq!(domain, None);
    }

    /// collect_result(): 空白だけの server / share / username と空の password は、その欄を返す（上の欄から順に判定）
    #[test]
    fn collect_result_rejects_blank_fields_in_order() {
        let all_blank = SmbConnectInput {
            server: " ".into(),
            share: "\t".into(),
            username: "\u{3000}".into(),
            password: String::new(),
            ..input()
        };
        assert_eq!(
            collect_result(all_blank).err(),
            Some(SmbConnectField::Server)
        );
        let cases = [
            (
                SmbConnectInput {
                    share: " \t ".into(),
                    username: " ".into(),
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Share,
            ),
            (
                SmbConnectInput {
                    username: " \u{3000} ".into(),
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Username,
            ),
            (
                SmbConnectInput {
                    password: String::new(),
                    ..input()
                },
                SmbConnectField::Password,
            ),
        ];
        for (inp, expected) in cases {
            assert_eq!(collect_result(inp).err(), Some(expected));
        }
    }

    /// collect_result(): 資格情報を使わないなら認証欄は見ず、資格情報なし・保存しない
    #[test]
    fn collect_result_without_creds_ignores_cred_fields() {
        let got = collect_result(SmbConnectInput {
            use_creds: false,
            username: " ".into(),
            password: String::new(),
            save_creds: true,
            ..input()
        })
        .unwrap();
        assert_eq!(got.credential, None);
        assert!(!got.save_credentials);
    }

    /// retry_after(): 到達不能・タイムアウト等、入力を直しても変わらない失敗では閉じる
    #[test]
    fn retry_after_closes_on_other_failures() {
        let r = edited_result();
        for code in [53, 64, 1219, 1231] {
            assert_eq!(
                SmbConnectInitial::retry_after(&conn(Some(code)), &r),
                None,
                "{code}"
            );
        }
        assert_eq!(SmbConnectInitial::retry_after(&conn(None), &r), None);
        assert_eq!(
            SmbConnectInitial::retry_after(&AppError::SmbTimeout { server: "s".into() }, &r),
            None
        );
    }
}
