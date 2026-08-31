use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

// コントロールID
const ID_URL_LABEL: i32 = 101;
const ID_URL_EDIT: i32 = 102;
const ID_NAME_LABEL: i32 = 103;
const ID_NAME_EDIT: i32 = 104;
const ID_OK_BTN: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
/// ラベル列の幅。#967 の横断確認で、120 では 2 行目のラベルが**両ロケールとも**収まらないと
/// 分かった（96 DPI 実測: 英語 `Display Name (optional):` 149px / 日本語「表示名（省略可）:」115px。
/// 日本語は 100% では収まるが、150% では枠 180px に対して 181px とわずかに溢れる）。
/// ラベルの STATIC は既定 `SS_LEFT` ＝ **ワードラップする**ので、溢れると末尾が切れるのではなく
/// 単語ごと 2 行目へ送られ、高さ 20 の枠外に消える。
///
/// [`DIALOG_WIDTH`] は 10 個のダイアログで共有する定数なので広げられない。ラベル列を広げたぶんは
/// そのまま入力欄が縮む。EDIT には `ES_AUTOHSCROLL` を付けた（#985）ので入力可能な文字数自体は
/// 表示幅に縛られないが、幅を削るほど一度に見渡せる URL は短くなる。そこで拡大は +12 に留め、
/// 残りは文言側で稼ぐ（英語 `Name (optional):` 101px / 日本語「表示名（任意）:」101px、いずれも
/// 枠 132px に対して 2 割以上の余裕）。折り返し判定は実測幅より厳しいので、数 % では足りない
/// （`batch_rename_dialog` の `LABEL_W` と同じ根拠。#967 の実機実測）。
const LABEL_WIDTH: i32 = 132;
const EDIT_X: i32 = 160;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const URL_Y: i32 = 20;
const NAME_Y: i32 = 55;
const BUTTON_Y: i32 = 103; // NAME_Y(55) + EDIT_HEIGHT(22) + 14 + BUTTON_AREA_TOP_MARGIN(12)
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 6] = [
    ID_URL_LABEL,
    ID_URL_EDIT,
    ID_NAME_LABEL,
    ID_NAME_EDIT,
    ID_OK_BTN,
    ID_CANCEL_BTN,
];

struct DialogState {
    result: Option<(String, String)>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（Win32 既定）。
        // URL 欄は表示幅より長い文字列を受け付ける必要があるため必須（#985）。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);

        // URL 行
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sharepoint-site-url-label"))
            .rect(MARGIN_LEFT, URL_Y + 2, LABEL_WIDTH, 20)
            .id(ID_URL_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, URL_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_URL_EDIT)
            .build()?;

        // 表示名行
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sharepoint-site-name-label"))
            .rect(MARGIN_LEFT, NAME_Y + 2, LABEL_WIDTH, 20)
            .id(ID_NAME_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(edit_style)
            .rect(EDIT_X, NAME_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_NAME_EDIT)
            .build()?;

        // OK / キャンセルボタン
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-ok"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(x_ok, s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_OK_BTN)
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

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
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

    fn validate_and_collect(&self, window: HWND) -> Option<(String, String)> {
        let url = Self::get_edit_text(window, ID_URL_EDIT);
        let url = url.trim().to_string();
        if url.is_empty() {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("sharepoint-site-dialog-title"),
                &crate::fl!("sharepoint-site-dialog-error-empty-url"),
            );
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), ID_URL_EDIT) {
                    let _ = SetFocus(Some(ctrl));
                }
            }
            return None;
        }
        let name = Self::get_edit_text(window, ID_NAME_EDIT);
        let name = name.trim().to_string();
        let label = if name.is_empty() { url.clone() } else { name };
        Some((url, label))
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SharepointSiteDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK_BTN => {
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

        let dpi = new_dpi;
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);

        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_URL_LABEL, MARGIN_LEFT, URL_Y + 2, LABEL_WIDTH, 20),
            (ID_URL_EDIT, EDIT_X, URL_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_NAME_LABEL, MARGIN_LEFT, NAME_Y + 2, LABEL_WIDTH, 20),
            (ID_NAME_EDIT, EDIT_X, NAME_Y, EDIT_WIDTH, EDIT_HEIGHT),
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
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_OK_BTN) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_ok,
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

pub struct SharepointSiteDialog;

impl SharepointSiteDialog {
    /// モーダルダイアログを表示する。
    /// OK で URL (必須) と表示名を入力して `Some((url, label))` を返す。キャンセルは `None`。
    pub fn show(parent: HWND, h_font: HFONT) -> Option<(String, String)> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("sharepoint-site-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSharepointSiteDialog"),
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
                log::error!("SharepointSiteDialog: failed to create window: {}", e);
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

    /// ラベル列に置く文言の実測最大幅（96 DPI・Segoe UI Variable Text 14px・
    /// `GetTextExtentPoint32W`）。英語 `Name (optional):` と日本語「表示名（任意）:」がどちらも
    /// 101px で最長（`Site URL:` は 54px、「サイト URL:」は 63px）。
    const WIDEST_LABEL_PX: i32 = 101;

    /// ラベル列が最長文言に対して十分な余裕を持つこと（#967）。
    ///
    /// ラベルの STATIC は既定 `SS_LEFT` ＝ ワードラップなので、幅を超えると末尾が切れるのではなく
    /// 単語ごと 2 行目へ送られ、高さ 20 の枠外に消える。折り返し判定は実測幅より厳しく、数 % の
    /// 余裕では足りない（旧 120px は英語 149px で常に、日本語 115px も 150% で折り返していた）。
    #[test]
    fn label_column_has_headroom_for_longest_label() {
        let required = WIDEST_LABEL_PX * 12 / 10;
        assert!(
            LABEL_WIDTH >= required,
            "LABEL_WIDTH {LABEL_WIDTH} が最長ラベル {WIDEST_LABEL_PX}px に対して 2 割の余裕（{required}）を持たない"
        );
    }

    /// ラベル列を広げても入力欄に食い込まず、入力欄が右余白を超えないこと（#967）。
    ///
    /// [`LABEL_WIDTH`] と [`EDIT_X`] は連動して動かす必要があり、片方だけ変えるとラベルが
    /// 入力欄の下に潜り込む（重なっても Win32 は何も言わない）。
    #[test]
    fn label_and_edit_columns_do_not_overlap() {
        let label_right = MARGIN_LEFT + LABEL_WIDTH;
        assert!(
            label_right <= EDIT_X,
            "ラベル右端 {label_right} が入力欄の左端 {EDIT_X} に食い込む"
        );
        let edit_right = EDIT_X + EDIT_WIDTH;
        assert!(
            edit_right <= DIALOG_WIDTH - 12,
            "入力欄右端 {edit_right} が右余白を超える"
        );
    }
}
