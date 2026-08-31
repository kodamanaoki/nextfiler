//! S3 接続ダイアログ（#407）。
//!
//! エンドポイント（host / port）・リージョン・アクセスキー ID・シークレットアクセスキーと、
//! 「HTTPS を使う」「資格情報を保存する」を収集する。`webdav_connect_dialog` と同じ
//! `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc` 構成。
//!
//! WebDAV 版との違い:
//!
//! - **匿名接続が無い。** S3 は署名の無い要求を（公開バケットの GET を除き）受け付けず、
//!   バケット一覧すら取れないため、アクセスキーは必須。
//! - **リージョン欄がある。** 署名の資格情報スコープに入るので、間違うと
//!   `SignatureDoesNotMatch` / `AuthorizationHeaderMalformed` で全操作が失敗する。
//! - **HTTPS 既定オンで、平文は `s3http://`。** 短いスキーム（`s3://`）が HTTPS 側。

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

use crate::domain::credential::Credential;
use crate::infrastructure::s3_filesystem::default_port;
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

/// リージョン未入力時の既定。AWS 以外（MinIO 等）でも広く受け入れられる値。
const DEFAULT_REGION: &str = "us-east-1";

// コントロール ID
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_REGION_LABEL: i32 = 105;
const ID_REGION_EDIT: i32 = 106;
const ID_PATH_LABEL: i32 = 107;
const ID_PATH_EDIT: i32 = 108;
const ID_KEY_LABEL: i32 = 109;
const ID_KEY_EDIT: i32 = 110;
const ID_SECRET_LABEL: i32 = 111;
const ID_SECRET_EDIT: i32 = 112;
const ID_SECURE: i32 = 113;
const ID_WARN: i32 = 114;
const ID_SAVE_CREDS: i32 = 115;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
/// ラベル列の幅。**最長ラベルは「シークレットアクセスキー:」**で、WebDAV 版の 100 はもちろん
/// 130 でも実機（150% DPI・日本語）で末尾が見切れた（実測して調整）。
const LABEL_WIDTH: i32 = 165;
const EDIT_X: i32 = 195;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const REGION_Y: i32 = 90;
const PATH_Y: i32 = 125;
const KEY_Y: i32 = 160;
const SECRET_Y: i32 = 195;
const SECURE_Y: i32 = 230;
const WARN_Y: i32 = 262;
const SAVE_CREDS_Y: i32 = 290;
const BUTTON_Y: i32 = 336;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 17] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_REGION_LABEL,
    ID_REGION_EDIT,
    ID_PATH_LABEL,
    ID_PATH_EDIT,
    ID_KEY_LABEL,
    ID_KEY_EDIT,
    ID_SECRET_LABEL,
    ID_SECRET_EDIT,
    ID_SECURE,
    ID_WARN,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// S3 接続ダイアログの結果。presentation の接続フローがこれを受けて資格情報の
/// 永続化・FS 解決を行う。
pub struct S3ConnectResult {
    pub host: String,
    pub port: u16,
    /// 接続後に開くパス（`/バケット/キー`。既定 `/` ＝ バケット一覧）。
    pub path: String,
    /// アクセスキー ID（`VirtualPath::S3` の `user` になる）。
    pub access_key_id: String,
    /// HTTPS（`s3://`）を使うか。偽なら平文 HTTP（`s3http://`）。
    pub secure: bool,
    pub credential: Credential,
    pub save_credentials: bool,
}

/// 入力されたエンドポイントからホスト名だけを取り出す。
///
/// AWS のコンソールから `https://s3.ap-northeast-1.amazonaws.com` のような URL を丸ごと
/// 貼っても通るよう、スキームと末尾のパスを落とす。ポートが付いていても host 側では捨てる
/// （ポート欄が別にあるため。取り込みは [`extract_port`]）。
fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    // `host:port` の port 側を落とす。IPv6 の角括弧表記は非対応（クライアント側も同様）。
    match authority.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            host.to_string()
        }
        _ => authority.to_string(),
    }
}

/// 入力されたエンドポイントにポートが含まれていれば取り出す。
///
/// `localhost:9000` を貼ったときにポート欄へ移せるようにするためのもの。
fn extract_port(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    let (_, port) = authority.rsplit_once(':')?;
    port.parse::<u16>().ok().filter(|p| *p > 0)
}

/// 入力された開始パスを `/バケット/キー` へ正規化する。
///
/// 空なら `/`（バケット一覧）。先頭 `/` を補い、末尾 `/` は落とす（ルートを除く）。
/// `s3://bucket/key` のような URL を貼られてもパス部だけを採る。
fn normalize_start_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let path_part = match trimmed.find("://") {
        Some(scheme_end) => {
            let after = &trimmed[scheme_end + 3..];
            match after.find('/') {
                Some(slash) => &after[slash..],
                None => "/",
            }
        }
        None => trimmed,
    };
    let with_leading = if path_part.starts_with('/') {
        path_part.to_string()
    } else {
        format!("/{path_part}")
    };
    let trimmed_end = with_leading.trim_end_matches('/');
    if trimmed_end.is_empty() {
        "/".to_string()
    } else {
        trimmed_end.to_string()
    }
}

/// 入力されたリージョンを正規化する。空なら [`DEFAULT_REGION`]。
fn normalize_region(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_REGION.to_string()
    } else {
        trimmed.to_string()
    }
}

struct DialogState {
    result: Option<S3ConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_path: String,
    initial_access_key_id: String,
    initial_secure: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端で入力を捨てる（#985）。
        // シークレットアクセスキー（40 文字）もエンドポイント URL も表示幅を超えるため必須。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let secret_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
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
            &crate::fl!("s3-connect-dialog-endpoint"),
        )?;
        text_edit(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("s3-connect-dialog-port"),
        )?;
        text_edit(
            REGION_Y,
            ID_REGION_LABEL,
            ID_REGION_EDIT,
            &crate::fl!("s3-connect-dialog-region"),
        )?;
        text_edit(
            PATH_Y,
            ID_PATH_LABEL,
            ID_PATH_EDIT,
            &crate::fl!("s3-connect-dialog-path"),
        )?;
        text_edit(
            KEY_Y,
            ID_KEY_LABEL,
            ID_KEY_EDIT,
            &crate::fl!("s3-connect-dialog-access-key"),
        )?;

        // シークレットアクセスキー行（伏せ字）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("s3-connect-dialog-secret-key"))
            .rect(MARGIN_LEFT, SECRET_Y + 2, LABEL_WIDTH, 20)
            .id(ID_SECRET_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(secret_style)
            .rect(EDIT_X, SECRET_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_SECRET_EDIT)
            .build()?;

        // HTTPS チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-use-tls"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SECURE_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SECURE)
            .build()?;

        // 平文警告ラベル（HTTPS オフ時のみ表示）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("s3-connect-dialog-plain-warning"))
            .rect(MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20)
            .id(ID_WARN)
            .build()?;

        // 資格情報を保存するチェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // 接続 / キャンセルボタン
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("s3-connect-dialog-connect"))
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

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("s3-connect-dialog-title"), msg);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), focus_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<S3ConnectResult> {
        let host_raw = Self::get_edit_text(window, ID_HOST_EDIT);
        let host = normalize_host(&host_raw);
        if host.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-endpoint"),
                ID_HOST_EDIT,
            );
            return None;
        }

        let secure = Self::is_checked(window, ID_SECURE);

        // ポートの決め方:
        //
        // 1. ポート欄が空、または**スキームの既定値のまま**なら、エンドポイント欄に書かれた
        //    ポートを優先する。ポート欄には起動時に既定値を入れてあるので、「空のときだけ」に
        //    するとこの経路が死に、`localhost:9000` を貼っても 443 のままになる（実機で発見）。
        // 2. ユーザーが既定と違う値を打っていればそれを尊重する。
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
                        &crate::fl!("s3-connect-dialog-error-invalid-port"),
                        ID_PORT_EDIT,
                    );
                    return None;
                }
            }
        };

        let region = normalize_region(&Self::get_edit_text(window, ID_REGION_EDIT));
        let path = normalize_start_path(&Self::get_edit_text(window, ID_PATH_EDIT));

        let access_key_id = Self::get_edit_text(window, ID_KEY_EDIT).trim().to_string();
        if access_key_id.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-access-key"),
                ID_KEY_EDIT,
            );
            return None;
        }
        // シークレットは前後の空白も有効な文字になりうるので trim しない。
        let secret_access_key = Self::get_edit_text(window, ID_SECRET_EDIT);
        if secret_access_key.is_empty() {
            Self::error(
                window,
                &crate::fl!("s3-connect-dialog-error-empty-secret-key"),
                ID_SECRET_EDIT,
            );
            return None;
        }

        let save_credentials = Self::is_checked(window, ID_SAVE_CREDS);
        Some(S3ConnectResult {
            host,
            port,
            path,
            access_key_id: access_key_id.clone(),
            secure,
            credential: Credential::AccessKey {
                access_key_id,
                secret_access_key,
                region,
            },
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
            log::error!("S3ConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        if !self.initial_host.is_empty() {
            Self::set_edit_text(window, ID_HOST_EDIT, &self.initial_host);
        }
        Self::set_edit_text(window, ID_PORT_EDIT, &self.initial_port.to_string());
        Self::set_edit_text(window, ID_REGION_EDIT, DEFAULT_REGION);
        Self::set_edit_text(window, ID_PATH_EDIT, &self.initial_path);
        if !self.initial_access_key_id.is_empty() {
            Self::set_edit_text(window, ID_KEY_EDIT, &self.initial_access_key_id);
        }
        Self::set_checked(window, ID_SECURE, self.initial_secure);
        Self::set_checked(window, ID_SAVE_CREDS, true);
        Self::update_plain_warning(window, self.initial_secure);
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
            (ID_REGION_LABEL, MARGIN_LEFT, REGION_Y + 2, LABEL_WIDTH, 20),
            (ID_REGION_EDIT, EDIT_X, REGION_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PATH_LABEL, MARGIN_LEFT, PATH_Y + 2, LABEL_WIDTH, 20),
            (ID_PATH_EDIT, EDIT_X, PATH_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_KEY_LABEL, MARGIN_LEFT, KEY_Y + 2, LABEL_WIDTH, 20),
            (ID_KEY_EDIT, EDIT_X, KEY_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_SECRET_LABEL, MARGIN_LEFT, SECRET_Y + 2, LABEL_WIDTH, 20),
            (ID_SECRET_EDIT, EDIT_X, SECRET_Y, EDIT_WIDTH, EDIT_HEIGHT),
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

pub struct S3ConnectDialog;

impl S3ConnectDialog {
    /// モーダルダイアログを表示する。接続が押されて検証に成功すれば `Some(result)`。
    /// `initial_*` を指定するとフィールドの初期値になる（アドレスバー
    /// `s3://KEY@host:port/bucket` からフォールバックで開く場合など）。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_path: Option<&str>,
        initial_access_key_id: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<S3ConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // 既定は HTTPS（オン）。アドレスバー `s3http://` で開いた場合のみ平文既定。
        let secure = initial_secure.unwrap_or(true);
        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or_else(|| default_port(secure)),
            initial_path: normalize_start_path(initial_path.unwrap_or("/")),
            initial_access_key_id: initial_access_key_id.unwrap_or("").to_string(),
            initial_secure: secure,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("s3-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerS3ConnectDialog"),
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
                log::error!("S3ConnectDialog: failed to create window: {}", e);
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
    fn test_normalize_host_strips_scheme_and_path() {
        // AWS コンソールからエンドポイント URL を丸ごと貼っても通る。
        assert_eq!(
            normalize_host("https://s3.ap-northeast-1.amazonaws.com"),
            "s3.ap-northeast-1.amazonaws.com"
        );
        assert_eq!(
            normalize_host("https://s3.example.com/some/path"),
            "s3.example.com"
        );
        assert_eq!(normalize_host("  s3.example.com  "), "s3.example.com");
    }

    /// ポートは host から落とす（ポート欄が別にあるため）。落とさないと
    /// `localhost:9000` がホスト名として署名に入り `SignatureDoesNotMatch` になる。
    #[test]
    fn test_normalize_host_drops_the_port() {
        assert_eq!(normalize_host("localhost:9000"), "localhost");
        assert_eq!(normalize_host("http://localhost:9000"), "localhost");
        // 数字でない部分はポートではない（ホスト名の一部として残す）。
        assert_eq!(normalize_host("host:notaport"), "host:notaport");
    }

    #[test]
    fn test_extract_port_from_pasted_endpoint() {
        assert_eq!(extract_port("localhost:9000"), Some(9000));
        assert_eq!(extract_port("http://localhost:9000/"), Some(9000));
        assert_eq!(extract_port("s3.example.com"), None);
        assert_eq!(extract_port("host:0"), None);
        assert_eq!(extract_port("host:99999"), None);
    }

    /// ポート欄が**既定値のまま**なら、エンドポイント欄に書かれたポートを優先すること。
    ///
    /// ポート欄には起動時に既定値が入るので、「空のときだけ」取り込む規則だと
    /// [`extract_port`] が事実上死に、`localhost:9000` を貼っても 443 のまま繋ぎに行く。
    /// `validate_and_collect` はウィンドウを要するため、判定式そのものをここで固定する。
    fn resolve_port(host_raw: &str, port_field: &str, secure: bool) -> u16 {
        let untouched =
            port_field.trim().is_empty() || port_field.trim() == default_port(secure).to_string();
        if untouched {
            extract_port(host_raw).unwrap_or_else(|| default_port(secure))
        } else {
            port_field.trim().parse::<u16>().unwrap()
        }
    }

    #[test]
    fn test_pasted_endpoint_port_wins_over_the_untouched_default() {
        // 既定値のまま → 貼られたポートを採る。
        assert_eq!(resolve_port("localhost:9000", "443", true), 9000);
        assert_eq!(resolve_port("localhost:9000", "80", false), 9000);
        // 空欄でも同じ。
        assert_eq!(resolve_port("localhost:9000", "", true), 9000);
        // ユーザーが既定と違う値を打っていればそちらを尊重する。
        assert_eq!(resolve_port("localhost:9000", "9443", true), 9443);
        // エンドポイントにポートが無ければスキームの既定。
        assert_eq!(resolve_port("s3.example.com", "443", true), 443);
        assert_eq!(resolve_port("s3.example.com", "", false), 80);
    }

    #[test]
    fn test_normalize_start_path_defaults_to_bucket_list() {
        assert_eq!(normalize_start_path(""), "/");
        assert_eq!(normalize_start_path("   "), "/");
        assert_eq!(normalize_start_path("/"), "/");
    }

    #[test]
    fn test_normalize_start_path_adds_leading_and_trims_trailing_slash() {
        assert_eq!(normalize_start_path("my-bucket"), "/my-bucket");
        assert_eq!(normalize_start_path("/my-bucket/"), "/my-bucket");
        assert_eq!(
            normalize_start_path("  my-bucket/photos  "),
            "/my-bucket/photos"
        );
    }

    #[test]
    fn test_normalize_start_path_accepts_pasted_url() {
        assert_eq!(
            normalize_start_path("s3://s3.example.com/my-bucket/photos"),
            "/my-bucket/photos"
        );
        assert_eq!(normalize_start_path("s3://s3.example.com"), "/");
    }

    /// リージョン未入力は `us-east-1`（MinIO の既定でもある）。空のまま署名すると
    /// 資格情報スコープが壊れて全操作が失敗する。
    #[test]
    fn test_normalize_region_defaults() {
        assert_eq!(normalize_region(""), "us-east-1");
        assert_eq!(normalize_region("   "), "us-east-1");
        assert_eq!(normalize_region(" ap-northeast-1 "), "ap-northeast-1");
        assert_eq!(normalize_region("auto"), "auto");
    }

    #[test]
    fn test_default_port_follows_scheme() {
        assert_eq!(default_port(true), 443);
        assert_eq!(default_port(false), 80);
    }
}
