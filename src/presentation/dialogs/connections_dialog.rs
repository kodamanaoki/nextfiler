//! 接続の管理ダイアログ（#1329）。
//!
//! SFTP / FTP / WebDAV / S3 / Seafile / MEGA の**保存済み接続**を一覧し、新規・編集・切断・削除を行う。
//! SMB は OS の接続（WNet）を張るため別ダイアログ（[`SmbConnectionsDialog`]）、クラウドは
//! データモデルが登録フォルダーで別系統のため [`CloudConnectionsDialog`] が担当する。
//!
//! # 切断と削除
//!
//! - **切断**: セッションを閉じてキャッシュから外すだけ。保存済み接続は残るので、次にその
//!   パスへ移動すると保存済み資格情報で自動的に再接続する。
//! - **削除**: 切断したうえで、接続設定・保存された資格情報・ホスト鍵／サーバー証明書の
//!   信頼記録まで消す。以後の移動は接続ダイアログへ誘導される。
//!
//! 「再接続」ボタンは**意図的に置かない**。接続型 FS はいずれも遅延接続で、押しても実際に
//! 繋がらず状態表示も変わらない（SMB の Reconnect は WNet が OS の接続を張るので実体がある）。
//!
//! [`SmbConnectionsDialog`]: crate::presentation::dialogs::smb_connections_dialog::SmbConnectionsDialog
//! [`CloudConnectionsDialog`]: crate::presentation::dialogs::cloud_connections_dialog::CloudConnectionsDialog

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_GETITEMCOUNT, LVM_GETSELECTEDCOUNT, LVM_GETSELECTIONMARK,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetClientRect, GetDlgItem, GetWindowRect, MF_STRING,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_TOPALIGN, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WM_SIZE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::w;

use crate::application::connection_manager_service::{
    ConnectionManagerService, ConnectionRow, endpoint_label, protocol_label,
};
use crate::domain::connection_profile::ConnectionProfile;
use crate::presentation::constants::id;
use crate::presentation::dialogs::connect_flow::{
    ConnectFlow, ConnectOutcome, ConnectionHolders, ConnectionKind,
};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_LISTVIEW: i32 = 101;
const ID_BTN_NEW: i32 = 102;
const ID_BTN_EDIT: i32 = 103;
const ID_BTN_DISCONNECT: i32 = 104;
const ID_BTN_FORGET: i32 = 105;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

/// 「新規」のポップアップメニューの項目 id。`TrackPopupMenu` は 0 を「選択なし」に使うため
/// 1 から採番する。
const MENU_NEW_SFTP: usize = 1;
const MENU_NEW_FTP: usize = 2;
const MENU_NEW_WEBDAV: usize = 3;
const MENU_NEW_S3: usize = 4;
const MENU_NEW_SEAFILE: usize = 5;
const MENU_NEW_MEGA: usize = 6;

const DIALOG_CLIENT_WIDTH: i32 = 560;
const MARGIN_H: i32 = 12;
const LISTVIEW_X: i32 = MARGIN_H;
const LISTVIEW_Y: i32 = 12;
const LISTVIEW_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const LISTVIEW_HEIGHT: i32 = 220;
const LISTVIEW_COL_WIDTHS: [i32; 3] = [90, 300, 130];
const BUTTON_W: i32 = 96;
const BUTTON_H: i32 = 30;
/// ボタン下マージン。
const BUTTON_BOTTOM: i32 = 12;
/// ボタン上のセパレータ〜ボタン間マージン。
const BUTTON_TOP_MARGIN: i32 = 12;
/// 初期ダイアログ高さ。
const DIALOG_CLIENT_HEIGHT: i32 =
    LISTVIEW_Y + LISTVIEW_HEIGHT + BUTTON_TOP_MARGIN + BUTTON_TOP_MARGIN + BUTTON_H + BUTTON_BOTTOM;

/// ボタンは右揃えで 5 個並ぶ（新規／編集／切断／削除／閉じる）。
const BUTTON_IDS: [i32; 5] = [
    ID_BTN_NEW,
    ID_BTN_EDIT,
    ID_BTN_DISCONNECT,
    ID_BTN_FORGET,
    ID_BTN_CLOSE,
];

/// `calc_right_aligned_buttons` へ渡す個数（表と 1 か所でずれないよう [`BUTTON_IDS`] から導く）。
const BUTTON_COUNT: i32 = BUTTON_IDS.len() as i32;

const ALL_CONTROL_IDS: [i32; 6] = [
    ID_LISTVIEW,
    ID_BTN_NEW,
    ID_BTN_EDIT,
    ID_BTN_DISCONNECT,
    ID_BTN_FORGET,
    ID_BTN_CLOSE,
];

/// 一覧の 1 行に出す 3 列を組み立てる。
///
/// 状態列は「アプリがこのエンドポイントの FS を保持しているか」であって、ソケットが今この
/// 瞬間張られているかではない（[`ConnectionRow::mounted`] の定義）。
fn row_columns(row: &ConnectionRow) -> [String; 3] {
    let status = if row.mounted {
        crate::fl!("connections-status-connected")
    } else {
        crate::fl!("connections-status-disconnected")
    };
    [
        protocol_label(&row.profile.scheme),
        endpoint_label(&row.profile),
        status,
    ]
}

/// 一覧の再構築後に選び直す行を決める。
///
/// **行番号より接続の identity を優先する。** [`ConnectionManagerService::rows`] は
/// プロトコル・ホスト・ポート・ユーザー名で並べ直すので、編集でそれらを変えると対象行の位置が
/// 動く。旧 index をそのまま選ぶと**別の接続がハイライトされ、続けて切断・削除すると意図しない
/// 接続を操作する**。
///
/// `preferred_key` が一覧に見つからない場合（削除した／編集で消えた）だけ行番号へ落ち、
/// 詰まってきた次の行（末尾なら最後の行）を選ぶ。
fn restored_selection(
    previous_index: Option<usize>,
    preferred_key: Option<&str>,
    rows: &[ConnectionRow],
) -> Option<usize> {
    if let Some(key) = preferred_key
        && let Some(index) = rows
            .iter()
            .position(|row| row.profile.credential_key() == key)
    {
        return Some(index);
    }
    let previous_index = previous_index?;
    if rows.is_empty() {
        return None;
    }
    Some(previous_index.min(rows.len() - 1))
}

struct DialogState {
    holders: ConnectionHolders,
    /// 一覧に表示している行。ListView の行番号はこの並びを指す。
    rows: Vec<ConnectionRow>,
    /// 次の再描画で選び直したい接続（`credential_key`）。編集で並び順が変わっても同じ接続を
    /// 選び続けるために、操作した側が「どれを選び直すか」を identity で置いていく。
    pending_selection: Option<String>,
    /// 新規接続が成功したときの接続先。`Some` になったらダイアログを閉じて呼び出し側が開く。
    outcome: Option<ConnectOutcome>,
    /// 削除して**もう使えなくなった**エンドポイント（[`ConnectionsDialogResult::invalidated`]）。
    invalidated: Vec<ConnectionProfile>,
    /// 接続し直したエンドポイント（[`ConnectionsDialogResult::reconnected`]）。
    reconnected: Vec<ConnectionProfile>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    client_w: i32,
    client_h: i32,
}

impl DialogState {
    /// 手放したエンドポイントを控える。同じダイアログで先に接続し直していた分は取り下げる。
    ///
    /// 同じ接続への操作は**後のものが最終状態**。「編集 → 切断」で付け替えを残すと、付け替えが
    /// 保存済み設定から黙って繋ぎ直して切断を取り消す（#2877）。
    fn note_invalidated(&mut self, profile: ConnectionProfile) {
        self.reconnected.retain(|p| !p.same_endpoint(&profile));
        self.invalidated.push(profile);
    }

    /// 接続し直したエンドポイントを控える。同じダイアログで先に手放していた分は取り下げる
    /// （「切断 → 編集」の最終状態は接続済み。タブはホームへ退避させず新しい接続へ付け替える）。
    ///
    /// 先に接続し直していた同じ接続の控えも置き換える。タブの表示ユーザーは控えのユーザーへ
    /// 書き換わる（#2886）ので、「alice → bob → carol」と 2 回編集して bob が残ると、実体は
    /// carol で動くのに bob と表示される。
    fn note_reconnected(&mut self, profile: ConnectionProfile) {
        self.withdraw_invalidated(&profile);
        self.reconnected.retain(|p| !p.same_endpoint(&profile));
        self.reconnected.push(profile);
    }

    /// 同じダイアログで先に手放していたエンドポイントを取り下げる（後の接続が最終状態）。
    fn withdraw_invalidated(&mut self, profile: &ConnectionProfile) {
        self.invalidated.retain(|p| !p.same_endpoint(profile));
    }

    /// レジストリを束ねたユースケースを組み立てて処理を行う。
    ///
    /// レジストリは `&dyn` の借用なので、サービスは操作のたびに作って捨てる（保持すると
    /// `DialogState` に自己参照のライフタイムが要る）。組み立ては `Vec` 1 本で済む。
    fn with_service<R>(&self, f: impl FnOnce(&ConnectionManagerService<'_>) -> R) -> R {
        let service = ConnectionManagerService::new(vec![
            self.holders.sftp.as_ref(),
            self.holders.ftp.as_ref(),
            self.holders.webdav.as_ref(),
            self.holders.s3.as_ref(),
            self.holders.seafile.as_ref(),
            self.holders.mega.as_ref(),
        ]);
        f(&service)
    }

    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(LISTVIEW_X, LISTVIEW_Y, LISTVIEW_WIDTH, LISTVIEW_HEIGHT)
            .id(ID_LISTVIEW)
            .build()?;

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
            }
        }

        let col_defs: &[(&str, i32)] = &[
            (
                &crate::fl!("connections-col-protocol"),
                s(LISTVIEW_COL_WIDTHS[0], dpi),
            ),
            (
                &crate::fl!("connections-col-endpoint"),
                s(LISTVIEW_COL_WIDTHS[1], dpi),
            ),
            (
                &crate::fl!("connections-col-status"),
                s(LISTVIEW_COL_WIDTHS[2], dpi),
            ),
        ];
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (i, (text, width)) in col_defs.iter().enumerate() {
                    let mut text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        cx: *width,
                        pszText: windows::core::PWSTR(text_wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(i)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        let btn_xs = DialogHelper::calc_right_aligned_buttons(
            s(DIALOG_CLIENT_WIDTH, dpi),
            BUTTON_COUNT,
            dpi,
        );
        let btn_labels = [
            crate::fl!("connections-btn-new"),
            crate::fl!("connections-btn-edit"),
            crate::fl!("connections-btn-disconnect"),
            crate::fl!("connections-btn-forget"),
            crate::fl!("common-close"),
        ];
        let btn_y = s(DIALOG_CLIENT_HEIGHT - BUTTON_BOTTOM - BUTTON_H, dpi);
        for (index, ((label, ctrl_id), x)) in btn_labels
            .iter()
            .zip(BUTTON_IDS.iter())
            .zip(btn_xs.iter())
            .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(*x, btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    /// ウィンドウサイズ変更時にコントロールを再配置する。
    fn resize_controls(&self, window: HWND) {
        let dpi = self.dpi;
        let (client_w, client_h) = (self.client_w, self.client_h);
        if client_w == 0 || client_h == 0 {
            return;
        }
        let button_bar_h = s(BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN, dpi);
        let lv_h = (client_h - s(LISTVIEW_Y, dpi) - button_bar_h).max(s(20, dpi));
        let lv_w = client_w - s(MARGIN_H * 2, dpi);
        let btn_y = client_h - s(BUTTON_H + BUTTON_BOTTOM, dpi);

        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetWindowPos(
                    lv,
                    None,
                    s(LISTVIEW_X, dpi),
                    s(LISTVIEW_Y, dpi),
                    lv_w,
                    lv_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let btn_xs = DialogHelper::calc_right_aligned_buttons(client_w, BUTTON_COUNT, dpi);
            for (ctrl_id, x) in BUTTON_IDS.iter().zip(btn_xs.iter()) {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        btn_y,
                        s(BUTTON_W, dpi),
                        s(BUTTON_H, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    /// 保存済み接続を読み直して ListView を描き直す。
    ///
    /// 一覧の再構築のたびに `rows` を作り直すので、行番号は常に表示と一致する。
    ///
    /// `LVM_DELETEALLITEMS` は選択も落とすため、**再構築の前後で選択行を持ち越す**。
    /// 持ち越さないと 1 操作するたびに選択が消えて編集／切断／削除が無効になり、そのつど
    /// 選び直さないと次の操作ができない（実機で確認）。削除で行が減った場合は、詰まって
    /// きた次の行（末尾なら最後の行）を選ぶ。
    fn refresh_list(&mut self, window: HWND) {
        let previous_index = Self::selected_row(window);
        let preferred_key = self.pending_selection.take();
        self.rows = self.with_service(|service| service.rows());
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);

            for (row_index, row) in self.rows.iter().enumerate() {
                for (col_index, text) in row_columns(row).iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut item = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row_index as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let message = if col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        message,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
        if let Some(row) = restored_selection(previous_index, preferred_key.as_deref(), &self.rows)
        {
            Self::select_item(window, row);
        }
        Self::update_button_states(window);
    }

    fn select_item(window: HWND, row: usize) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let count = SendMessageW(lv, LVM_GETITEMCOUNT, None, None).0;
            if count <= 0 || row >= count as usize {
                return;
            }
            let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            let mut item = LVITEMW {
                stateMask: flags,
                state: flags,
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    /// 選択行が要るボタン（編集／切断／削除）を選択有無で有効・無効にする。
    fn update_button_states(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let has_sel = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 > 0;
            for ctrl_id in [ID_BTN_EDIT, ID_BTN_DISCONNECT, ID_BTN_FORGET] {
                if let Ok(btn) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = EnableWindow(btn, has_sel);
                }
            }
        }
    }

    fn selected_row(window: HWND) -> Option<usize> {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return None;
            };
            if SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 == 0 {
                return None;
            }
            let sel = SendMessageW(lv, LVM_GETSELECTIONMARK, None, None).0;
            if sel < 0 { None } else { Some(sel as usize) }
        }
    }

    /// 「新規」: プロトコルを選ばせてから、そのプロトコルの接続フローを実行する。
    ///
    /// 接続に成功したら [`Self::outcome`] へ接続先を控えてダイアログを閉じる（呼び出し側が
    /// そこへ移動する）。プロトコルごとに接続ダイアログの入力項目が違うため、1 枚の汎用
    /// フォームにはせず既存の各接続ダイアログをそのまま使う。
    fn handle_new(&mut self, window: HWND) {
        let Some(kind) = Self::pick_protocol(window) else {
            return;
        };
        let outcome = ConnectFlow::connect(window, self.h_font, &self.holders, kind, None);
        if let Some(outcome) = outcome {
            // 既存のエンドポイントへ登録内容を変えて新規で繋いだ場合も、ホルダーは旧インスタンスを
            // 置き換える。付け替えは `outcome` を受け取った呼び出し側（`navigate_after_connect`）が
            // 行うので、ここでは控えず、先に控えていた分（手放した・編集で繋ぎ直した）も取り下げる
            // ——2 回付け替えると検索結果のタブが検索をやり直す（#2877）。
            self.withdraw_invalidated(&outcome.profile);
            self.reconnected
                .retain(|p| !p.same_endpoint(&outcome.profile));
            self.outcome = Some(outcome);
            DialogHelper::restore_parent_and_close(window);
        }
    }

    /// 「新規」ボタンの直下にプロトコル選択のポップアップメニューを出す。
    fn pick_protocol(window: HWND) -> Option<ConnectionKind> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let items = [
                (MENU_NEW_SFTP, crate::fl!("connections-new-sftp")),
                (MENU_NEW_FTP, crate::fl!("connections-new-ftp")),
                (MENU_NEW_WEBDAV, crate::fl!("connections-new-webdav")),
                (MENU_NEW_S3, crate::fl!("connections-new-s3")),
                (MENU_NEW_SEAFILE, crate::fl!("connections-new-seafile")),
                (MENU_NEW_MEGA, crate::fl!("connections-new-mega")),
            ];
            for (item_id, label) in &items {
                let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    *item_id,
                    windows::core::PCWSTR(wide.as_ptr()),
                );
            }

            // 「新規」ボタンの左下に出す（画面座標）。ボタンが取れない場合はダイアログの左下。
            let mut origin = POINT::default();
            let anchor = GetDlgItem(Some(window), ID_BTN_NEW).unwrap_or(window);
            let mut rect = RECT::default();
            if GetWindowRect(anchor, &mut rect).is_ok() {
                origin.x = rect.left;
                origin.y = rect.bottom;
            }

            let selected = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                origin.x,
                origin.y,
                None,
                window,
                None,
            );
            let _ = DestroyMenu(menu);

            match selected.0 as usize {
                MENU_NEW_SFTP => Some(ConnectionKind::Sftp),
                MENU_NEW_FTP => Some(ConnectionKind::Ftp),
                MENU_NEW_WEBDAV => Some(ConnectionKind::WebDav),
                MENU_NEW_S3 => Some(ConnectionKind::S3),
                MENU_NEW_SEAFILE => Some(ConnectionKind::Seafile),
                MENU_NEW_MEGA => Some(ConnectionKind::Mega),
                // 0 は「何も選ばずに閉じた」。
                _ => None,
            }
        }
    }

    /// 「編集」: 保存済みの値を初期値に接続ダイアログを開き、確立できたら保存し直す。
    ///
    /// 接続先そのもの（scheme / host / port / アクセスキー ID）を変えた場合は
    /// [`ConnectionManagerService::forget_replaced`] が古いエントリを後始末する——
    /// 保存し直しただけでは古いプロファイルと DPAPI ファイルが孤児として残るため。
    fn handle_edit(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(kind) = ConnectionKind::from_scheme(&row.profile.scheme) else {
            // 一覧に載るのは接続型 FS だけなので通常は起こらない（将来スキームを足したときの保険）。
            log::warn!(
                "ConnectionsDialog: no connect dialog for scheme {}",
                row.profile.scheme
            );
            return;
        };

        let Some(outcome) =
            ConnectFlow::connect(window, self.h_font, &self.holders, kind, Some(&row.profile))
        else {
            // 取り消したら選択はそのまま（identity は変わっていない）。
            self.pending_selection = Some(row.profile.credential_key());
            return;
        };

        // 接続先を変えた場合、再描画後の行番号は別の接続を指す。選び直す先を identity で控える。
        self.pending_selection = Some(outcome.profile.credential_key());

        // 置き換えで消える側は、開いているペインから見ると「削除された接続」と同じ。
        if !row.profile.same_endpoint(&outcome.profile) {
            self.note_invalidated(row.profile.clone());
        }
        // 接続先を変えずに登録内容を変えた編集では、ホルダーが旧インスタンスを retire して
        // 置き換える。そのエンドポイントを開いているタブを新しいインスタンスへ付け替えさせる
        // （#2877。登録内容が同じなら置き換わっておらず、付け替えは何もしない）。
        self.note_reconnected(outcome.profile.clone());

        if let Err(e) = self.with_service(|service| service.forget_replaced(&row, &outcome.profile))
        {
            // 新しい接続は保存できているので、残ったのは古いエントリの後始末だけ。
            // 一覧に古い行が残るのを見せてしまうため、黙らせずに提示する。
            DialogHelper::show_error_message(
                window,
                &crate::fl!("connections-dialog-title"),
                &crate::fl!(
                    "connections-error-forget-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                ),
            );
        }
    }

    /// 「切断」: セッションを閉じてキャッシュから外す。保存済み接続は残す。
    fn handle_disconnect(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        // 切断は identity を変えないが、行番号ではなく identity で選び直しておけば
        // 別セッションが一覧を書き換えていても同じ接続に留まる。
        self.pending_selection = Some(row.profile.credential_key());
        self.with_service(|service| service.disconnect(&row));
        // 切断もペインへ反映させる。キャッシュから外すだけでは、その接続を開いているペインが
        // 掴んだままの FS を使い続ける——WebDAV / S3 は HTTP クライアントごと保持しているので、
        // 一覧は「未接続」なのに実際には繋がったまま操作できてしまう。
        self.note_invalidated(row.profile.clone());
    }

    /// 「削除」: 何を消すかを確認したうえで、接続設定・資格情報・TOFU 記録まで消す。
    fn handle_forget(&mut self, window: HWND) {
        let Some(index) = Self::selected_row(window) else {
            return;
        };
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };

        // 元に戻せない操作なので、消す対象を並べて確認する。
        let confirmed = DialogHelper::confirm_yes_no(
            window,
            &crate::fl!("connections-forget-confirm-title"),
            &crate::fl!(
                "connections-forget-confirm-message",
                endpoint = format!(
                    "{} {}",
                    protocol_label(&row.profile.scheme),
                    endpoint_label(&row.profile)
                )
            ),
        );
        if !confirmed {
            return;
        }

        match self.with_service(|service| service.forget(&row)) {
            Ok(()) => self.note_invalidated(row.profile.clone()),
            Err(e) => DialogHelper::show_error_message(
                window,
                &crate::fl!("connections-dialog-title"),
                &crate::fl!(
                    "connections-error-forget-failed",
                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                ),
            ),
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn button_area_top(&self) -> Option<i32> {
        if self.client_h == 0 {
            return None;
        }
        Some(self.client_h - s(BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("ConnectionsDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        unsafe {
            let mut rect = RECT::default();
            if GetClientRect(window, &mut rect).is_ok() {
                self.client_w = rect.right - rect.left;
                self.client_h = rect.bottom - rect.top;
            }
        }
        self.resize_controls(window);
        self.refresh_list(window);
        Self::select_item(window, 0);
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetFocus(Some(lv));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_NEW => {
                self.handle_new(window);
                // 新規接続が成立していればウィンドウは閉じている（再描画しない）。
                if self.outcome.is_none() {
                    self.refresh_list(window);
                }
            }
            ID_BTN_EDIT => {
                self.handle_edit(window);
                self.refresh_list(window);
            }
            ID_BTN_DISCONNECT => {
                self.handle_disconnect(window);
                self.refresh_list(window);
            }
            ID_BTN_FORGET => {
                self.handle_forget(window);
                self.refresh_list(window);
            }
            ID_BTN_CLOSE => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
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
            // コントロールの再配置は WM_SIZE が行うので、ここは列幅だけ更新する。
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (i, &width) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(width, new_dpi) as isize)),
                    );
                }
            }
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
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_NOTIFY {
            Self::update_button_states(window);
            return None;
        }
        if message == WM_SIZE {
            let new_w = (lparam.0 & 0xFFFF) as i32;
            let new_h = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if new_w > 0 && new_h > 0 {
                self.client_w = new_w;
                self.client_h = new_h;
                self.resize_controls(window);
                unsafe {
                    let _ = InvalidateRect(Some(window), None, true);
                }
            }
            return Some(LRESULT(0));
        }
        None
    }
}

/// 接続の管理ダイアログの結果。
#[derive(Default)]
pub struct ConnectionsDialogResult {
    /// 新規接続が成立した場合の接続先（呼び出し側がそこへ移動する）。
    pub outcome: Option<ConnectOutcome>,
    /// このダイアログで**手放した**エンドポイント（切断・削除・編集で置き換えられた旧接続）。
    ///
    /// ホルダーのキャッシュから外しても、**ペインが既に掴んでいる `Arc<dyn FileSystem>` までは
    /// 無効化できない**。特に WebDAV / S3 は HTTP クライアントが資格情報ごと生きているため、
    /// 切断後も「未接続」表示のまま操作でき、削除後も消したはずの資格情報で通信できてしまう。
    /// 呼び出し側はこの一覧を見て、該当するペインをその場から離脱させる。
    pub invalidated: Vec<ConnectionProfile>,
    /// このダイアログの「編集」で**接続し直した**エンドポイント（#2877）。「新規」の接続先は
    /// [`outcome`](Self::outcome) を受け取る側が付け替えるのでここには載せない。
    ///
    /// 同じエンドポイントへ登録内容（ユーザー名・資格情報）を変えて繋ぎ直すと、ホルダーが旧
    /// インスタンスを retire して新しいものに置き換える（同じ内容なら置き換えず、付け替えは
    /// 何もしない）。そこを開いているペインは旧 `Arc` を掴んだままなので、呼び出し側はこの一覧を
    /// 見て、該当するタブを同じ場所のまま新しいインスタンスへ付け替える。
    /// [`invalidated`](Self::invalidated) とは重ならない（同じ接続は後の操作だけが残る）。
    pub reconnected: Vec<ConnectionProfile>,
}

pub struct ConnectionsDialog;

impl ConnectionsDialog {
    /// 接続の管理ダイアログをモーダルで表示する。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        holders: ConnectionHolders,
    ) -> ConnectionsDialogResult {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            holders,
            rows: Vec::new(),
            pending_selection: None,
            outcome: None,
            invalidated: Vec::new(),
            reconnected: Vec::new(),
            h_font,
            owned_font: None,
            dpi,
            client_w: 0,
            client_h: 0,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerConnectionsDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_THICKFRAME,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                // `Rc::into_raw` で渡した所有権をここで回収する（wndproc は借用しかしていない）。
                let state = unsafe { Rc::from_raw(state_ptr) };
                let mut state = state.borrow_mut();
                ConnectionsDialogResult {
                    outcome: state.outcome.take(),
                    invalidated: std::mem::take(&mut state.invalidated),
                    reconnected: std::mem::take(&mut state.reconnected),
                }
            }
            Err(e) => {
                log::error!("ConnectionsDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                ConnectionsDialogResult::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::connection_profile::ConnectionProfile;
    use crate::domain::connection_registry::ConnectionRegistry;
    use crate::domain::error::AppError;

    /// 一覧の行を組み立てるだけのレジストリ（`row_columns` を実データ無しで確かめる）。
    struct StubRegistry {
        profiles: Vec<ConnectionProfile>,
        mounted: bool,
    }

    impl ConnectionRegistry for StubRegistry {
        fn list(&self) -> Vec<ConnectionProfile> {
            self.profiles.clone()
        }
        fn is_mounted(&self, _profile: &ConnectionProfile) -> bool {
            self.mounted
        }
        fn disconnect(&self, _profile: &ConnectionProfile) {}
        fn forget(&self, _profile: &ConnectionProfile) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn profile(scheme: &str, host: &str, port: u16, user: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: Some(user.to_string()),
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn columns_for(scheme: &str, mounted: bool) -> [String; 3] {
        let registry = StubRegistry {
            profiles: vec![profile(scheme, "host.example", 2222, "alice")],
            mounted,
        };
        let service = ConnectionManagerService::new(vec![&registry]);
        row_columns(&service.rows()[0])
    }

    #[test]
    fn test_row_columns_show_protocol_endpoint_and_status() {
        crate::tests::i18n::init_i18n();
        let cols = columns_for("sftp", true);
        assert_eq!(cols[0], "SFTP");
        assert_eq!(cols[1], "alice@host.example:2222");
        assert_eq!(cols[2], crate::fl!("connections-status-connected"));
    }

    #[test]
    fn test_row_columns_status_follows_mounted() {
        crate::tests::i18n::init_i18n();
        // 状態列は「アプリが FS を保持しているか」。取り違えると切断済みを接続中と見せる。
        let connected = columns_for("sftp", true);
        let disconnected = columns_for("sftp", false);
        assert_ne!(
            connected[2], disconnected[2],
            "接続中と未接続で別の文言が出ること"
        );
        assert_eq!(
            disconnected[2],
            crate::fl!("connections-status-disconnected")
        );
    }

    #[test]
    fn test_button_layout_covers_every_button() {
        // 生成・再配置・フォント適用が同じ表を読むこと（追加時の付け忘れを構造的に防ぐ）。
        for id in BUTTON_IDS {
            assert!(
                ALL_CONTROL_IDS.contains(&id),
                "ボタン {id} が ALL_CONTROL_IDS に無い（DPI 変更でフォントが取り残される）"
            );
        }
        assert!(ALL_CONTROL_IDS.contains(&ID_LISTVIEW));
        assert_eq!(ALL_CONTROL_IDS.len(), BUTTON_IDS.len() + 1);
    }

    #[test]
    fn test_listview_fits_above_the_button_bar() {
        // 初期高さの内訳が破綻していないこと（ボタン帯とリストが重ならない）。
        let button_bar_top = DIALOG_CLIENT_HEIGHT - (BUTTON_H + BUTTON_BOTTOM + BUTTON_TOP_MARGIN);
        assert!(
            LISTVIEW_Y + LISTVIEW_HEIGHT <= button_bar_top,
            "リストの下端 {} がボタン帯の上端 {} を越えている",
            LISTVIEW_Y + LISTVIEW_HEIGHT,
            button_bar_top
        );
        let total_col_width: i32 = LISTVIEW_COL_WIDTHS.iter().sum();
        assert!(
            total_col_width <= LISTVIEW_WIDTH,
            "列幅の合計 {total_col_width} がリスト幅 {LISTVIEW_WIDTH} を越えている"
        );
    }

    #[test]
    fn test_buttons_fit_in_the_initial_width() {
        // ボタンは 5 個ある（既存ダイアログより 1 個多い）。右揃えの左端が負にならないこと。
        let xs = DialogHelper::calc_right_aligned_buttons(DIALOG_CLIENT_WIDTH, BUTTON_COUNT, 96);
        assert_eq!(xs.len(), BUTTON_IDS.len());
        assert!(
            xs[0] >= MARGIN_H,
            "左端のボタンが左マージン {MARGIN_H} からはみ出す: x={}",
            xs[0]
        );
    }

    /// `rows()` と同じ並び（プロトコル → ホスト）で 3 行を作る。
    fn sample_rows() -> Vec<ConnectionRow> {
        let registry = StubRegistry {
            profiles: vec![
                profile("sftp", "a.example", 22, "u"),
                profile("sftp", "b.example", 22, "u"),
                profile("sftp", "c.example", 22, "u"),
            ],
            mounted: false,
        };
        ConnectionManagerService::new(vec![&registry]).rows()
    }

    #[test]
    fn test_restored_selection_keeps_the_row_across_a_refresh() {
        // 操作のたびに選択が消えると、編集／切断／削除がそのつど無効になる（実機で踏んだ）。
        let rows = sample_rows();
        assert_eq!(restored_selection(Some(1), None, &rows), Some(1));
        assert_eq!(restored_selection(Some(0), None, &rows), Some(0));
    }

    #[test]
    fn test_restored_selection_clamps_after_a_delete() {
        // 末尾を削除したら、消えた行番号ではなく最後の行を選ぶ。
        let rows = sample_rows();
        assert_eq!(restored_selection(Some(3), None, &rows), Some(2));
        // 選択が無ければ選び直さない。空になったら選べない。
        assert_eq!(restored_selection(None, None, &rows), None);
        assert_eq!(restored_selection(Some(0), None, &[]), None);
    }

    #[test]
    fn test_restored_selection_follows_the_identity_when_the_row_moved() {
        // 編集でホストを変えると並び順が動く。行番号のままだと**別の接続**を選んでしまい、
        // 続けて切断・削除すると意図しない接続を操作する。
        let rows = sample_rows();
        let moved = rows[2].profile.credential_key(); // c.example（元は行 0 を編集したつもり）
        assert_eq!(
            restored_selection(Some(0), Some(&moved), &rows),
            Some(2),
            "identity が行番号より優先されること"
        );
    }

    #[test]
    fn test_restored_selection_falls_back_when_the_identity_is_gone() {
        // 指定した接続が一覧から消えている（削除された・別セッションが消した）場合は行番号へ落ちる。
        let rows = sample_rows();
        assert_eq!(
            restored_selection(Some(1), Some("sftp_gone_example_p22"), &rows),
            Some(1)
        );
        assert_eq!(
            restored_selection(Some(9), Some("sftp_gone_example_p22"), &rows),
            Some(2),
            "行番号へ落ちたうえで末尾へ寄せる"
        );
    }

    #[test]
    fn test_popup_menu_ids_are_distinct_and_nonzero() {
        // `TrackPopupMenu` は 0 を「選択なし」に使う。0 を割り当てると取り消しと区別が付かない。
        let ids = [
            MENU_NEW_SFTP,
            MENU_NEW_FTP,
            MENU_NEW_WEBDAV,
            MENU_NEW_S3,
            MENU_NEW_SEAFILE,
            MENU_NEW_MEGA,
        ];
        assert!(ids.iter().all(|id| *id != 0));
        let unique: std::collections::BTreeSet<_> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
    }

    fn dialog_state() -> DialogState {
        DialogState {
            holders: ConnectionHolders {
                sftp: crate::infrastructure::sftp_filesystem::SftpConnections::for_test(),
                ftp: crate::infrastructure::ftp_filesystem::FtpConnections::for_test(),
                webdav: crate::infrastructure::webdav_filesystem::WebDavConnections::for_test(),
                s3: crate::infrastructure::s3_filesystem::S3Connections::for_test(),
                seafile: crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
                mega: crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            },
            rows: Vec::new(),
            pending_selection: None,
            outcome: None,
            invalidated: Vec::new(),
            reconnected: Vec::new(),
            h_font: HFONT::default(),
            owned_font: None,
            dpi: 96,
            client_w: 0,
            client_h: 0,
        }
    }

    /// **同じ接続への操作は後のものだけが残る**（#2877）。
    ///
    /// 「編集 → 切断」で付け替えが残ると、呼び出し側の付け替えが保存済み設定から黙って
    /// 繋ぎ直して切断を取り消す。「切断 → 編集」で退避が残ると、繋ぎ直したのにタブがホームへ
    /// 飛ばされる。別の接続は互いに取り下げない。
    #[test]
    fn the_later_operation_on_the_same_endpoint_wins() {
        let nas = profile("sftp", "nas.local", 22, "alice");
        let nas_as_bob = profile("sftp", "nas.local", 22, "bob");
        let other = profile("sftp", "other.local", 22, "alice");

        let mut edited_then_disconnected = dialog_state();
        edited_then_disconnected.note_reconnected(other.clone());
        edited_then_disconnected.note_reconnected(nas.clone());
        edited_then_disconnected.note_invalidated(nas_as_bob.clone());
        assert_eq!(edited_then_disconnected.reconnected, vec![other.clone()]);
        assert_eq!(
            edited_then_disconnected.invalidated,
            vec![nas_as_bob.clone()]
        );

        let mut disconnected_then_edited = dialog_state();
        disconnected_then_edited.note_invalidated(other.clone());
        disconnected_then_edited.note_invalidated(nas.clone());
        disconnected_then_edited.note_reconnected(nas_as_bob.clone());
        assert_eq!(disconnected_then_edited.invalidated, vec![other]);
        assert_eq!(disconnected_then_edited.reconnected, vec![nas_as_bob]);
    }

    /// **同じ接続を 2 回編集したら、後の控えだけが残る**（#2886）。タブの表示ユーザーは控えの
    /// ユーザーへ書き換わるので、先の控えが残ると実体と違うユーザーを表示する。
    #[test]
    fn editing_the_same_endpoint_twice_keeps_only_the_later_user() {
        let nas_as_bob = profile("sftp", "nas.local", 22, "bob");
        let nas_as_carol = profile("sftp", "nas.local", 22, "carol");
        let other = profile("sftp", "other.local", 22, "alice");

        let mut state = dialog_state();
        state.note_reconnected(other.clone());
        state.note_reconnected(nas_as_bob);
        state.note_reconnected(nas_as_carol.clone());

        assert_eq!(state.reconnected, vec![other, nas_as_carol]);
    }
}
