//! 除外してコピー / 移動の除外パターン入力ダイアログ（#1406）。
//!
//! `copy-excluding` / `move-excluding` の入口から開く。入力は `;` 区切りの複数パターンで、
//! 解析は [`ExcludePatterns`](crate::domain::exclude_patterns::ExcludePatterns) が行う
//! ——ここでは生の文字列を受け渡すだけで、解析・履歴の保存は呼び出し側
//! （`FileOperationController::handle_transfer_excluding`）の役目。
//!
//! エディット部は**編集可能な COMBOBOX**（`CBS_DROPDOWN`）。ドロップダウンには過去の入力
//! 履歴を上から並べ、候補から選ぶことも新しく打つこともできる——バッチリネームの名前付き
//! プリセット欄（`batch_rename_dialog.rs`）と同じ理由で、選ぶ欄と打つ欄を分けない。

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CBS_AUTOHSCROLL, CBS_DROPDOWN, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

const ID_HINT: i32 = 101;
const ID_LABEL: i32 = 102;
const ID_COMBO: i32 = 103;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// レイアウト定数（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 460;
const MARGIN_X: i32 = 16;
const HINT_Y: i32 = 16;
/// 例と書式を示す説明文は 3 行ぶん確保する（STATIC は既定で折り返す。#967）。ja は 2 行に
/// 収まるが行の高さは 1 行 20px 前後あり、34px では 2 行目の下端が切れた（実機 144/96 DPI で
/// 実測）。en は ja より長く 3 行になる。
const HINT_H: i32 = 64;
const ROW_GAP: i32 = 12;
/// 「除外するパターン」（ja）が 1 行で収まる幅。88px では末尾の 1 文字が切れた（実測で
/// 96 DPI 換算 96px 要る）。en（Exclude patterns）も同程度。
const LABEL_W: i32 = 120;
const LABEL_GAP: i32 = 8;
/// 閉じているときの見かけの高さ。フォントが実際の高さを決める（COMBOBOX の慣習）。
const COMBO_CLOSED_H: i32 = 24;
/// COMBOBOX の高さは**ドロップダウンを開いたときの高さ**として解釈される
/// （`batch_rename_dialog` / `file_operation_dialog` と同じ）。履歴は数件見える程度に。
const COMBO_DROP_H: i32 = COMBO_CLOSED_H + 18 * 6;
const COMBO_Y: i32 = HINT_Y + HINT_H + ROW_GAP;
const BUTTON_AREA_TOP: i32 = COMBO_Y + COMBO_CLOSED_H + ROW_GAP;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

struct DialogState {
    /// 説明文（ヒント）。
    hint: String,
    /// 過去の入力履歴。先頭が最新（呼び出し側で整列済み）。
    history: Vec<String>,
    /// エディット部の初期値。
    initial: String,
    /// OK で確定した入力。キャンセル・閉じるでは `None` のまま。
    result: Option<String>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn combo_text(window: HWND) -> String {
        unsafe {
            let Ok(combo) = GetDlgItem(Some(window), ID_COMBO) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(combo);
            if len <= 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(combo, &mut buffer);
            String::from_utf16_lossy(&buffer[..read as usize])
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        let dpi = self.dpi;

        let content_w = DIALOG_WIDTH - MARGIN_X * 2;
        let _ = ControlBuilder::new(window, dpi)
            .text(&self.hint)
            .rect(MARGIN_X, HINT_Y, content_w, HINT_H)
            .id(ID_HINT)
            .build();

        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!("dialog-exclude-label"))
            .rect(MARGIN_X, COMBO_Y + 4, LABEL_W, COMBO_CLOSED_H)
            .id(ID_LABEL)
            .build();

        let combo_x = MARGIN_X + LABEL_W + LABEL_GAP;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | WINDOW_STYLE(CBS_DROPDOWN as u32)
                    | WINDOW_STYLE(CBS_AUTOHSCROLL as u32),
            )
            .rect(
                combo_x,
                COMBO_Y,
                DIALOG_WIDTH - MARGIN_X - combo_x,
                COMBO_DROP_H,
            )
            .id(ID_COMBO)
            .build();

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("common-ok"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_HINT, ID_LABEL, ID_COMBO, ID_OK, ID_CANCEL],
            self.h_font,
        );

        if let Ok(combo) = combo {
            unsafe {
                for item in &self.history {
                    let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = SendMessageW(
                        combo,
                        CB_ADDSTRING,
                        Some(WPARAM(0)),
                        Some(LPARAM(wide.as_ptr() as isize)),
                    );
                }
                let wide: Vec<u16> = self
                    .initial
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(combo, PCWSTR(wide.as_ptr()));
                let _ = SetFocus(Some(combo));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        // コンボの通知（CBN_*）は `id` が `ID_COMBO` のまま届く。ここで見ているのは
        // OK / キャンセルの id だけなので、コンボの通知だけでは閉じない
        // （#2240 で id を見ずに閉じる既存ダイアログが露見した反省）。
        match id {
            ID_OK => {
                self.result = Some(Self::combo_text(window));
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        // DPI 変更（`on_dpi_changed`）で作ったフォントの後始末。`show` が消すのは最初の
        // フォントだけなので、ここで消さないとモニターを跨ぐたびに 1 個ずつ漏れる。
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_HINT, ID_LABEL, ID_COMBO, ID_OK, ID_CANCEL],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
            self.h_font = new_font;
        }

        let scale = |v: i32| s(v, new_dpi);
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

            let content_w = DIALOG_WIDTH - MARGIN_X * 2;
            let combo_x = MARGIN_X + LABEL_W + LABEL_GAP;
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let places: [(i32, (i32, i32, i32, i32)); 5] = [
                (ID_HINT, (MARGIN_X, HINT_Y, content_w, HINT_H)),
                (ID_LABEL, (MARGIN_X, COMBO_Y + 4, LABEL_W, COMBO_CLOSED_H)),
                (
                    ID_COMBO,
                    (
                        combo_x,
                        COMBO_Y,
                        DIALOG_WIDTH - MARGIN_X - combo_x,
                        COMBO_DROP_H,
                    ),
                ),
                (ID_OK, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
                (ID_CANCEL, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
            ];
            for (index, (id, (x, y, w, h))) in places.into_iter().enumerate() {
                let Ok(ctrl) = GetDlgItem(Some(window), id) else {
                    continue;
                };
                let x = if id == ID_OK || id == ID_CANCEL {
                    buttons[index - 3]
                } else {
                    scale(x)
                };
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x,
                    scale(y),
                    scale(w),
                    scale(h),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }
}

pub struct ExcludePatternDialog {
    parent: HWND,
}

impl ExcludePatternDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 除外パターンを尋ねる。`None` は中断（キャンセル・閉じる）。
    ///
    /// `is_move` でタイトルを出し分ける。`initial` はエディット部の初期値（履歴の先頭、
    /// 無ければ空文字。呼び出し側が決める）。`history` はドロップダウンに並べる過去の入力。
    pub fn show(
        &self,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: HFONT,
    ) -> Option<String> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            hint: crate::fl!("dialog-exclude-hint"),
            history: history.to_vec(),
            initial: initial.to_string(),
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = if is_move {
            crate::fl!("dialog-exclude-title-move")
        } else {
            crate::fl!("dialog-exclude-title-copy")
        };
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerExcludePatternDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}
