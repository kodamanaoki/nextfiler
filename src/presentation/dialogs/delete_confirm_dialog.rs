use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, GetDlgItem, HICON, IDI_WARNING, IMAGE_ICON, LB_ADDSTRING, LR_COPYDELETEORG,
    LR_SHARED, LoadImageW, MoveWindow, SM_CXICON, STM_SETICON, SendMessageW, SetWindowPos,
    WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

const ID_LABEL: i32 = 101;
const ID_LISTBOX: i32 = 102;

// リストボックス高さ（96 DPI 基準）
const LISTBOX_HEIGHT: i32 = 148;

// ボタンエリア内の上余白（96 DPI 基準）
const BUTTON_TOP_MARGIN: i32 = 12;

// アイコン配置定数（96 DPI 基準、create_icon_control の固定位置に合わせる）
const ICON_X: i32 = 12;
const ICON_Y: i32 = 12;
const ICON_LABEL_GAP: i32 = 16; // アイコン右端〜ラベル左端の間隔
const LABEL_HEIGHT: i32 = 24;
const LABEL_RIGHT_MARGIN: i32 = 12;

// 余白定数（96 DPI 基準、アイコン下の余白はアイコン上 ICON_Y と同値で統一）
const ICON_LISTBOX_MARGIN: i32 = ICON_Y; // アイコン下端〜リストボックス上端
const ICON_BUTTON_MARGIN: i32 = ICON_Y; // アイコン下端〜ボタンエリア上端（1件時）
const LISTBOX_BUTTON_MARGIN: i32 = 12; // リストボックス下端〜ボタンエリア上端（96 DPI 基準）

// ボタン下の余白（96 DPI 基準）
const BUTTON_BOTTOM_MARGIN: i32 = 12;

fn calc_label_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_X) + icon_size + scale(ICON_LABEL_GAP)
}

/// ラベルの高さ（96 DPI 基準）。恒久削除（#862）は「元に戻せません」の警告を足すぶん
/// 文が長く 1 行に収まらないため 2 行分確保する（STATIC は既定で折り返す）。
fn label_height(permanent: bool) -> i32 {
    if permanent {
        LABEL_HEIGHT * 2
    } else {
        LABEL_HEIGHT
    }
}

fn calc_label_y(icon_size: i32, permanent: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    // アイコンとラベルを垂直センター揃え
    scale(ICON_Y) + icon_size / 2 - scale(label_height(permanent)) / 2
}

fn calc_label_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - calc_label_x(icon_size, scale) - scale(LABEL_RIGHT_MARGIN)
}

fn calc_listbox_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_Y) + icon_size + scale(ICON_LISTBOX_MARGIN)
}

fn calc_button_area_top(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    if multi {
        calc_listbox_y(icon_size, scale) + scale(LISTBOX_HEIGHT) + scale(LISTBOX_BUTTON_MARGIN)
    } else {
        scale(ICON_Y) + icon_size + scale(ICON_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_button_area_top(icon_size, multi, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

use crate::presentation::dialogs::control_builder::{ControlBuilder, NoTabStop};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::DIALOG_WIDTH;
use std::cell::RefCell;
use std::rc::Rc;

pub struct DeleteConfirmDialog {
    parent: HWND,
}

struct DialogState {
    result: bool,
    items: Vec<String>,
    /// ごみ箱を経由しない恒久削除か（#862）。警告文言とラベル高さを切り替える。
    permanent: bool,
    h_font: HFONT,
    owned_font: Option<HFONT>, // DPI変更時に自前で生成したフォント（on_destroyで解放）
    icon_size: i32,
    icon_hwnd: HWND,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        items: &[String],
        permanent: bool,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<(i32, HWND)> {
        let scale = |v: i32| scale_to_dpi(v, dpi);

        // 警告アイコン（アイコンサイズは GetSystemMetricsForDpi(SM_CXICON, dpi) に基づく）
        let (icon_ctrl, icon_size) = DialogHelper::create_icon_control(window, IDI_WARNING, dpi)?;

        // ラベル（アイコンと垂直センター揃え）
        let label_text = match (permanent, items.len() == 1) {
            (false, true) => crate::fl!("confirmation-delete-single", name = items[0].as_str()),
            (false, false) => crate::fl!("confirmation-delete-multiple", count = items.len()),
            (true, true) => crate::fl!(
                "confirmation-delete-permanent-single",
                name = items[0].as_str()
            ),
            (true, false) => crate::fl!(
                "confirmation-delete-permanent-multiple",
                count = items.len()
            ),
        };
        ControlBuilder::new(window, dpi)
            .text(&label_text)
            .rect_raw(
                calc_label_x(icon_size, &scale),
                calc_label_y(icon_size, permanent, &scale),
                calc_label_width(icon_size, &scale),
                scale(label_height(permanent)),
            )
            .id(ID_LABEL)
            .build()?;

        // リストボックス（複数件のみ表示: 1件の場合は WS_VISIBLE を付けない / LBS_NOSEL=0x4000）
        let listbox_style = if items.len() > 1 {
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x4000)
        } else {
            WS_CHILD | WS_VSCROLL | WINDOW_STYLE(0x4000)
        };
        let listbox = ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .no_tab_stop(NoTabStop::ReadOnlyList)
            .style(listbox_style)
            .rect_raw(
                scale(20),
                calc_listbox_y(icon_size, &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
            )
            .id(ID_LISTBOX)
            .build()?;

        // リストボックスへ項目を追加
        for item in items {
            let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // Apply font to controls
        DialogHelper::apply_font_to_controls(window, &[ID_LABEL, ID_LISTBOX], h_font);

        // フォント適用後にリストボックスを再配置する。
        // LBS_NOSEL の LISTBOX はフォント変更後のアイテム高さで整数倍に高さを自動丸めするため、
        // WM_SETFONT の後で MoveWindow を再呼び出しして正しいアイテム高さが使われるようにする。
        unsafe {
            let _ = MoveWindow(
                listbox,
                scale(20),
                calc_listbox_y(icon_size, &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
                false,
            );
        }

        // OK / Cancel ボタン（右揃え）
        let button_area_top = calc_button_area_top(icon_size, items.len() > 1, &scale);
        let x_positions = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, dpi);
        let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        Ok((icon_size, icon_ctrl))
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (items, h_font, dpi) = (self.items.clone(), self.h_font, self.dpi);
        match unsafe { Self::create_controls(window, &items, self.permanent, h_font, dpi) } {
            Ok((icon_size, icon_hwnd)) => {
                self.icon_size = icon_size;
                self.icon_hwnd = icon_hwnd;
                LRESULT(0)
            }
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                LRESULT(-1)
            }
        }
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let scale = |v: i32| scale_to_dpi(v, new_dpi);
        let new_icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, new_dpi) };
        self.icon_size = new_icon_size;

        unsafe {
            use crate::presentation::constants::id as const_id;

            // ダイアログ本体を推奨サイズ・位置へ移動
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // フォントを新 DPI サイズで再生成して全コントロールへ先に適用する。
            // LBS_NOSEL の LISTBOX は MoveWindow 時点のアイテム高さを使って整数倍に高さを自動丸めする。
            // フォント適用を MoveWindow より前に行うことで、正しい new_dpi のアイテム高さが使われる。
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                // 前回の DPI 変更で生成したフォントを解放
                if let Some(old) = self.owned_font.take() {
                    let _ = windows::Win32::Graphics::Gdi::DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &[ID_LABEL, ID_LISTBOX, const_id::ID_OK, const_id::ID_CANCEL],
                    new_font,
                );
            }

            // アイコンを新 DPI サイズでロードして差し替え
            if let Ok(shared) = LoadImageW(None, IDI_WARNING, IMAGE_ICON, 0, 0, LR_SHARED)
                && let Ok(resized) = CopyImage(
                    shared,
                    IMAGE_ICON,
                    new_icon_size,
                    new_icon_size,
                    LR_COPYDELETEORG,
                )
            {
                SendMessageW(
                    self.icon_hwnd,
                    STM_SETICON,
                    Some(WPARAM(HICON(resized.0).0 as usize)),
                    None,
                );
            }
            // アイコンコントロールを再配置
            let _ = MoveWindow(
                self.icon_hwnd,
                scale(ICON_X),
                scale(ICON_Y),
                new_icon_size,
                new_icon_size,
                true,
            );

            // ラベルを再配置
            if let Ok(label) = GetDlgItem(Some(window), ID_LABEL) {
                let _ = MoveWindow(
                    label,
                    calc_label_x(new_icon_size, &scale),
                    calc_label_y(new_icon_size, self.permanent, &scale),
                    calc_label_width(new_icon_size, &scale),
                    scale(label_height(self.permanent)),
                    true,
                );
            }

            // リストボックスを再配置（フォント適用済みのため正しい new_dpi アイテム高さで自動丸め）
            if let Ok(listbox) = GetDlgItem(Some(window), ID_LISTBOX) {
                let _ = MoveWindow(
                    listbox,
                    scale(20),
                    calc_listbox_y(new_icon_size, &scale),
                    scale(360),
                    scale(LISTBOX_HEIGHT),
                    true,
                );
            }

            // OK / Cancel ボタンを再配置
            let multi = self.items.len() > 1;
            let button_area_top = calc_button_area_top(new_icon_size, multi, &scale);
            let x_positions =
                DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
            let btn_w = scale(BUTTON_WIDTH);
            let btn_h = scale(BUTTON_HEIGHT);
            if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
            }
            if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
            }

            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if id == const_id::ID_OK {
            self.result = true;
        }
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| scale_to_dpi(v, self.dpi);
        Some(calc_button_area_top(
            self.icon_size,
            self.items.len() > 1,
            &scale,
        ))
    }
}

/// ダイアログが抱える表示用の名前（#1987）。双方向制御文字は `<U+202E>` の綴りへ開く。
///
/// [`DialogState::items`] は見出しの `{$name}` と一覧のリストボックスの**両方**の材料なので、
/// 抱える前に 1 回通す。ここは**消す物を確かめる最後の画面**で、`photo\u{202E}gnp.exe` が
/// `photoexe.png` に見えたまま「はい」を押させてはいけない。
///
/// 削除そのものが引くのは呼び出し元が持つ実パスで、この文字列ではない。
fn display_items(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|name| crate::domain::suspicious_name::display_safe(name).into_owned())
        .collect()
}

impl DeleteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, items: &[String], h_font: HFONT, permanent: bool) -> bool {
        let class_name = w!("NextFilerDeleteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(icon_size, items.len() > 1, &scale);

        let state = Rc::new(RefCell::new(DialogState {
            result: false,
            items: display_items(items),
            permanent,
            h_font,
            owned_font: None,
            icon_size: 0,               // on_create で更新される
            icon_hwnd: HWND::default(), // on_create で更新される
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = if permanent {
            crate::fl!("confirmation-title-delete-permanent")
        } else {
            crate::fl!("confirmation-title")
        };
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: scale(DIALOG_WIDTH),
                height: dialog_height,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return false;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}

#[cfg(test)]
mod tests {
    use super::display_items;

    /// #1987: 消す物を確かめる画面で双方向制御文字を開く。
    ///
    /// [`DialogState::items`] は 1 件のときの見出しの `{$name}` と、複数件のときの
    /// リストボックスの**両方**の材料。抱える前に 1 回通してあるので、どちらの経路でも
    /// 同じ綴りが出る。
    #[test]
    fn the_names_shown_before_deleting_open_bidi_controls() {
        let shown = display_items(&["photo\u{202E}gnp.exe".to_string(), "notes.txt".to_string()]);
        assert_eq!(shown, vec!["photo<U+202E>gnp.exe", "notes.txt"]);
    }
}
