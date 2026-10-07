use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS, LVM_GETSELECTEDCOUNT,
    LVM_GETSELECTIONMARK, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::smb_connection_service::{SmbConnectionService, is_smb_auth_failure};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::smb_connect_dialog::{SmbConnectDialog, SmbConnectInitial};

// コントロール ID
const ID_LISTVIEW: i32 = 101;
const ID_BTN_NEW: i32 = 102;
const ID_BTN_RECONNECT: i32 = 103;
const ID_BTN_REMOVE: i32 = 104;
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 492;
const MARGIN_H: i32 = 12; // 左右マージン（= dialog_helper の MARGIN_RIGHT と一致）
const LISTVIEW_X: i32 = MARGIN_H; // 12
const LISTVIEW_Y: i32 = 12;
const LISTVIEW_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2; // 468
const LISTVIEW_HEIGHT: i32 = 190;
const LISTVIEW_COL_WIDTHS: [i32; 3] = [160, 160, 120]; // 各カラム幅（96 DPI 基準）
const LISTVIEW_SEPARATOR_GAP: i32 = 12; // リストビュー下端と区切り線の間のマージン
const BUTTON_AREA_TOP_Y: i32 = LISTVIEW_Y + LISTVIEW_HEIGHT + LISTVIEW_SEPARATOR_GAP; // 214
const BUTTON_Y: i32 = BUTTON_AREA_TOP_Y + 12; // 226  (グレーエリア内の上パディング)
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12; // 268

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

const ALL_CONTROL_IDS: [i32; 5] = [
    ID_LISTVIEW,
    ID_BTN_NEW,
    ID_BTN_RECONNECT,
    ID_BTN_REMOVE,
    ID_BTN_CLOSE,
];

struct DialogState {
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // CommonControls 初期化
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }

        // ListView
        let lv_style =
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS);
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(lv_style)
            .rect(LISTVIEW_X, LISTVIEW_Y, LISTVIEW_WIDTH, LISTVIEW_HEIGHT)
            .id(ID_LISTVIEW)
            .build()?;

        // ListView 拡張スタイル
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

        // カラム追加
        let col_defs: &[(&str, i32)] = &[
            (
                &crate::fl!("smb-connections-dialog-col-server"),
                s(LISTVIEW_COL_WIDTHS[0], dpi),
            ),
            (
                &crate::fl!("smb-connections-dialog-col-share"),
                s(LISTVIEW_COL_WIDTHS[1], dpi),
            ),
            (
                &crate::fl!("smb-connections-dialog-col-status"),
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

        // ボタン（右揃え: New / Reconnect / Remove / Close の順）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 4, dpi);
        let btn_labels = [
            (crate::fl!("smb-connections-dialog-btn-new"), ID_BTN_NEW),
            (
                crate::fl!("smb-connections-dialog-btn-reconnect"),
                ID_BTN_RECONNECT,
            ),
            (
                crate::fl!("smb-connections-dialog-btn-remove"),
                ID_BTN_REMOVE,
            ),
            (crate::fl!("common-close"), ID_BTN_CLOSE),
        ];
        for (index, ((label, ctrl_id), x)) in btn_labels.iter().zip(btn_xs.iter()).enumerate() {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(label)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(*x, s(BUTTON_Y, dpi), s(96, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        // フォント適用
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);

        Ok(())
    }

    /// ListView に接続一覧を再描画する。
    fn refresh_list(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);

            let configs = SmbConnectionService::list();
            for (i, cfg) in configs.iter().enumerate() {
                let share = cfg.path.as_deref().unwrap_or_default();
                let status = if SmbConnectionService::is_connected(&cfg.host, share) {
                    crate::fl!("smb-connections-dialog-status-connected")
                } else {
                    crate::fl!("smb-connections-dialog-status-disconnected")
                };

                let mut server_wide: Vec<u16> =
                    cfg.host.encode_utf16().chain(std::iter::once(0)).collect();
                let mut item = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 0,
                    pszText: windows::core::PWSTR(server_wide.as_mut_ptr()),
                    cchTextMax: server_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_INSERTITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut item as *mut _ as isize)),
                );

                // share 列
                let mut share_wide: Vec<u16> =
                    share.encode_utf16().chain(std::iter::once(0)).collect();
                let mut sub1 = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 1,
                    pszText: windows::core::PWSTR(share_wide.as_mut_ptr()),
                    cchTextMax: share_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut sub1 as *mut _ as isize)),
                );

                // status 列
                let mut status_wide: Vec<u16> =
                    status.encode_utf16().chain(std::iter::once(0)).collect();
                let mut sub2 = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: 2,
                    pszText: windows::core::PWSTR(status_wide.as_mut_ptr()),
                    cchTextMax: status_wide.len() as i32,
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_SETITEMW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut sub2 as *mut _ as isize)),
                );
            }
        }
        Self::update_button_states(window);
    }

    /// 選択行有無に応じてボタンの有効・無効を切り替える。
    fn update_button_states(window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            let has_sel = sel_count > 0;

            for id in [ID_BTN_RECONNECT, ID_BTN_REMOVE] {
                if let Ok(btn) = GetDlgItem(Some(window), id) {
                    let _ = EnableWindow(btn, has_sel);
                }
            }
        }
    }

    /// 選択されている行のインデックスを返す。
    fn selected_index(window: HWND) -> Option<i32> {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return None;
            };
            let sel_count = SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0;
            if sel_count == 0 {
                return None;
            }
            let sel = SendMessageW(lv, LVM_GETSELECTIONMARK, None, None).0;
            if sel < 0 { None } else { Some(sel as i32) }
        }
    }
}

impl DialogState {
    /// 接続ダイアログを開いて接続し、成功したら保存して一覧を更新する。
    /// 入力で直りうる失敗（[`SmbConnectInitial::retry_after`]）なら、書き換えた後の入力と username を
    /// 埋めて開き直す。
    fn prompt_and_connect(window: HWND, h_font: HFONT, mut initial: SmbConnectInitial) {
        use crate::infrastructure::smb_filesystem::SmbConnectionManager;
        loop {
            let Some(r) = SmbConnectDialog::show(window, h_font, &initial) else {
                return;
            };
            match SmbConnectionManager::connect(&r.server, &r.share, r.credential.as_ref()) {
                Ok(()) => {
                    if let Err(e) = SmbConnectionService::add(&r) {
                        log::error!("SmbConnectionService::add failed: {}", e);
                    }
                    Self::refresh_list(window);
                    return;
                }
                // このダイアログは独自 wndproc で WindowState / dialog_service / toast_manager を
                // 持たず、かつ AppError を「接続に失敗しました: {…}」等の操作固有メッセージで包んで
                // modal 内表示する。汎用の ErrorPresenter::post_notify は適用せず、意図的に例外とする（#696）。
                Err(e) => {
                    DialogHelper::show_error_message(
                        window,
                        &crate::fl!("smb-connections-dialog-title"),
                        &crate::fl!(
                            "smb-connect-dialog-error-connect-failed",
                            message =
                                crate::presentation::error_notification::ErrorPresenter::localize(
                                    &e
                                )
                        ),
                    );
                    // ダイアログから送った入力の失敗なので、共有名の誤り（67 / 1244）や直前の失敗の
                    // 残り（31）でも開き直す（#2503）。［再接続］ボタン自身の失敗の分岐とは別。
                    match SmbConnectInitial::retry_after(&e, &r) {
                        Some(next) => initial = next,
                        None => return,
                    }
                }
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP_Y, self.dpi))
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SmbConnectionsDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        Self::refresh_list(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_BTN_NEW => {
                Self::prompt_and_connect(window, self.h_font, SmbConnectInitial::default());
            }
            ID_BTN_RECONNECT => {
                if let Some(idx) = Self::selected_index(window) {
                    let configs = SmbConnectionService::list();
                    if let Some(cfg) = configs.get(idx as usize) {
                        let server = cfg.host.clone();
                        let share = cfg.path.clone().unwrap_or_default();
                        match SmbConnectionService::reconnect(&server, &share) {
                            Ok(()) => {
                                Self::refresh_list(window);
                            }
                            Err(e) => {
                                DialogHelper::show_error_message(
                                    window,
                                    &crate::fl!("smb-connections-dialog-title"),
                                    &crate::fl!(
                                        "smb-connections-dialog-error-reconnect-failed",
                                        message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                                    ),
                                );

                                // 認証系の失敗なら username を埋めた接続ダイアログで再入力させる。
                                // 一覧ダイアログの wndproc は &mut WindowState を握らないので、
                                // 直に入れ子で開いてよい（［新規］と同じ）。#1940 の投函はメイン窓を
                                // 親にしペイン移動まで行うので不適。
                                if is_smb_auth_failure(&e) {
                                    Self::prompt_and_connect(
                                        window,
                                        self.h_font,
                                        SmbConnectInitial::from_profile(
                                            cfg,
                                            SmbConnectionService::has_saved_credential(
                                                &server, &share,
                                            ),
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ID_BTN_REMOVE => {
                if let Some(idx) = Self::selected_index(window) {
                    let configs = SmbConnectionService::list();
                    if let Some(cfg) = configs.get(idx as usize) {
                        let server = cfg.host.clone();
                        let share = cfg.path.clone().unwrap_or_default();
                        if let Err(e) = SmbConnectionService::remove(&server, &share) {
                            DialogHelper::show_error_message(
                                window,
                                &crate::fl!("smb-connections-dialog-title"),
                                &crate::fl!(
                                    "smb-connections-dialog-error-remove-failed",
                                    message = crate::presentation::error_notification::ErrorPresenter::localize(&e)
                                ),
                            );
                        }
                        Self::refresh_list(window);
                    }
                }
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
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                let _ = SetWindowPos(
                    lv,
                    None,
                    s(LISTVIEW_X, dpi),
                    s(LISTVIEW_Y, dpi),
                    s(LISTVIEW_WIDTH, dpi),
                    s(LISTVIEW_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                // カラム幅を新しい DPI に合わせて更新する
                for (i, &w) in LISTVIEW_COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(i)),
                        Some(LPARAM(s(w, dpi) as isize)),
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 4, dpi);
            let btn_ids = [ID_BTN_NEW, ID_BTN_RECONNECT, ID_BTN_REMOVE, ID_BTN_CLOSE];
            for (ctrl_id, x) in btn_ids.iter().zip(btn_xs.iter()) {
                if let Ok(btn) = GetDlgItem(Some(window), *ctrl_id) {
                    let _ = SetWindowPos(
                        btn,
                        None,
                        *x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(BUTTON_H, dpi),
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
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_NOTIFY {
            Self::update_button_states(window);
        }
        None
    }
}

pub struct SmbConnectionsDialog;

impl SmbConnectionsDialog {
    /// 管理ダイアログをモーダルで表示する。
    pub fn show(parent: HWND, h_font: HFONT) {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            h_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("smb-connections-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSmbConnectionsDialog"),
            title: &title,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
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
            }
            Err(e) => {
                log::error!("SmbConnectionsDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
            }
        }
    }
}
