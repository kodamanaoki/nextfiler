//! 暗号化書庫のパスワード入力ダイアログ（#1397）。
//!
//! # どこから出るか
//!
//! 出るのは**利用者が明示的に始めた 4 経路**だけである（一覧と預け方の違いは
//! [`ArchivePassword`](crate::application::archive_password::ArchivePassword) の説明）。
//!
//! - 展開コマンド（`ExtractJob` → [`JobUiDelegate::ask_archive_password`]）。ワーカースレッド
//!   から開くので、上書き確認ダイアログ（#801）と同じくメインウィンドウを親にしたモーダルを
//!   その場で作る。
//! - 書庫から外へのコピー／移動（`CopyJob` / `MoveJob` → `open_read_with_password`、#2187）。
//!   展開と同じ `JobUiDelegate` 経由でワーカースレッドから開く。
//! - `archive://` を開こうとして「鍵が要る」で失敗したナビゲーション（UI スレッドの
//!   `DirectoryListingController`）。
//! - 明示コマンド「書庫のパスワードを入力」（`ArchivePasswordController`、#2177。
//!   [`ArchivePasswordPrompt::Explicit`]）。
//!
//! provider の `read_entry` からは**出さない**。プレビュー・内容検索・ネストした書庫への
//! 進入がそこを引くため、利用者が始めていない走査からモーダルが飛び出す
//! （[`ArchivePassword`](crate::application::archive_password::ArchivePassword) の説明）。
//!
//! [`JobUiDelegate::ask_archive_password`]:
//!     crate::domain::job_ui::JobUiDelegate::ask_archive_password
//!
//! # 入力した値をどこにも残さない
//!
//! 入力欄は `ES_PASSWORD`（伏せ字）で、値はダイアログの状態と戻り値にしか現れない。
//! ログにも履歴（`HistoryManager`）にも渡さない——アドレス入力欄と違い、ここは**履歴に
//! 残ってはいけない**種類の入力である。

use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

const ID_MESSAGE: i32 = 101;
const ID_LABEL: i32 = 102;
const ID_EDIT: i32 = 103;

/// BS_DEFPUSHBUTTON: Enter で発火する既定ボタン。
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// レイアウト定数（96 DPI 基準）。
const DIALOG_WIDTH: i32 = 420;
const MARGIN_X: i32 = 16;
const MESSAGE_Y: i32 = 16;
/// 説明文は書庫名を含むので 2 行ぶん確保する（STATIC は既定で折り返す。#967）。
const MESSAGE_H: i32 = 36;
const ROW_GAP: i32 = 12;
const LABEL_W: i32 = 88;
const LABEL_GAP: i32 = 8;
const EDIT_H: i32 = 24;
/// ラベルは EDIT と同じ高さの枠に置き、文字の縦位置をおおよそ揃える。
const EDIT_Y: i32 = MESSAGE_Y + MESSAGE_H + ROW_GAP;
const BUTTON_AREA_TOP: i32 = EDIT_Y + EDIT_H + ROW_GAP;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

struct DialogState {
    /// 説明文（書庫名を差し込み済み）。1 回目と再入力で文言が変わる。
    message: String,
    /// OK で確定した入力。キャンセル・閉じるでは `None` のまま。
    result: Option<String>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn edit_text(window: HWND) -> String {
        unsafe {
            let Ok(edit) = GetDlgItem(Some(window), ID_EDIT) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(edit);
            if len <= 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(edit, &mut buffer);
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
            .text(&self.message)
            .rect(MARGIN_X, MESSAGE_Y, content_w, MESSAGE_H)
            .id(ID_MESSAGE)
            .build();

        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!("archive-password-label"))
            .rect(MARGIN_X, EDIT_Y + 4, LABEL_W, EDIT_H)
            .id(ID_LABEL)
            .build();

        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        // パスワードは表示幅より長くなりうるため必須。
        let edit_x = MARGIN_X + LABEL_W + LABEL_GAP;
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WINDOW_STYLE(ES_PASSWORD as u32)
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
            .ex_style(WS_EX_CLIENTEDGE)
            .rect(edit_x, EDIT_Y, DIALOG_WIDTH - MARGIN_X - edit_x, EDIT_H)
            .id(ID_EDIT)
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
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_MESSAGE, ID_LABEL, ID_EDIT, ID_OK, ID_CANCEL],
            self.h_font,
        );

        // 開いた直後に打ち始められるようにする（このダイアログの用は入力 1 つだけ）。
        if let Ok(edit) = unsafe { GetDlgItem(Some(window), ID_EDIT) } {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK => {
                self.result = Some(Self::edit_text(window));
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                // `result` は `None` のまま＝中断。空文字（鍵なし）と区別する。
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
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_MESSAGE, ID_LABEL, ID_EDIT, ID_OK, ID_CANCEL],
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
            let edit_x = MARGIN_X + LABEL_W + LABEL_GAP;
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let places: [(i32, (i32, i32, i32, i32)); 5] = [
                (ID_MESSAGE, (MARGIN_X, MESSAGE_Y, content_w, MESSAGE_H)),
                (ID_LABEL, (MARGIN_X, EDIT_Y + 4, LABEL_W, EDIT_H)),
                (
                    ID_EDIT,
                    (edit_x, EDIT_Y, DIALOG_WIDTH - MARGIN_X - edit_x, EDIT_H),
                ),
                (ID_OK, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
                (ID_CANCEL, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
            ];
            for (index, (id, (x, y, w, h))) in places.into_iter().enumerate() {
                let Ok(ctrl) = GetDlgItem(Some(window), id) else {
                    continue;
                };
                // ボタンだけは右詰めの実座標を使う（幅から逆算するので 96 DPI 基準を持たない）。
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

/// 書庫の鍵を尋ねる文言の種類（#1397 / #2177）。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArchivePasswordPrompt {
    /// 書庫を開こうとして「鍵が要る」で失敗した（「〜はパスワードで保護されています」）。
    Required,
    /// 直前に渡した鍵が拒否された（「パスワードが違います」）。同じ文言で出し直すと、届いて
    /// いないのか間違っていたのかを区別できない。
    Retry,
    /// 利用者が明示コマンドで預けに来た（#2177。「〜のパスワードを入力してください」）。書庫が
    /// 暗号化されているかは分からないので「保護されています」とは言わない。
    Explicit,
}

pub struct ArchivePasswordDialog {
    parent: HWND,
}

impl ArchivePasswordDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// パスワードを尋ねる。`None` は中断（キャンセル・閉じる）。
    ///
    /// `prompt` で文言を出し分ける（[`ArchivePasswordPrompt`]）。同じ文言のまま出し直すと、
    /// 利用者は**入力が届いていないのか間違っていたのか**を区別できない。
    pub fn show(
        &self,
        archive_name: &str,
        prompt: ArchivePasswordPrompt,
        h_font: HFONT,
    ) -> Option<String> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        // h_font が null なら既定ダイアログフォント（Body 14px）を生成して他と統一する。
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let message = match prompt {
            ArchivePasswordPrompt::Retry => {
                crate::fl!("archive-password-retry-prompt", name = archive_name)
            }
            ArchivePasswordPrompt::Required => {
                crate::fl!("archive-password-prompt", name = archive_name)
            }
            ArchivePasswordPrompt::Explicit => {
                crate::fl!("archive-password-entry-prompt", name = archive_name)
            }
        };

        let state = Rc::new(RefCell::new(DialogState {
            message,
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("archive-password-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerArchivePasswordDialog"),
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
