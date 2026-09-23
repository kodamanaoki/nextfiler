use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GetDlgItem, HICON, IDI_WARNING,
    IMAGE_ICON, LB_ADDSTRING, LR_COPYDELETEORG, LR_SHARED, LoadImageW, MoveWindow, SM_CXICON,
    STM_SETICON, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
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
/// 文が長く 1 行に収まらないため 2 行分確保する（STATIC は既定で折り返す）。条件付き削除
/// （#2240）の見出し（`summary`）は件数・条件・注記を 1 文に収めるのでさらに長く、4 行分
/// 確保する。
fn label_height(permanent: bool, has_summary: bool) -> i32 {
    if has_summary {
        LABEL_HEIGHT * 4
    } else if permanent {
        LABEL_HEIGHT * 2
    } else {
        LABEL_HEIGHT
    }
}

/// ラベルの上端。既定はアイコンと垂直センター揃え。
///
/// 見出し（`summary`, #2240）のときは**アイコンの上端に揃える**。ラベルがアイコンより
/// 高いので、センター揃えのままだと上端が負になって 1 行目（件数）が切れ、下端はリスト
/// ボックスへ食い込む。
fn calc_label_y(
    icon_size: i32,
    permanent: bool,
    has_summary: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    if has_summary {
        return scale(ICON_Y);
    }
    scale(ICON_Y) + icon_size / 2 - scale(label_height(permanent, has_summary)) / 2
}

fn calc_label_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - calc_label_x(icon_size, scale) - scale(LABEL_RIGHT_MARGIN)
}

/// リストボックスの上端。アイコンの下端とラベルの下端のうち低い方の下に置く。
fn calc_listbox_y(icon_size: i32, has_summary: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    let icon_bottom = scale(ICON_Y) + icon_size;
    let label_bottom = if has_summary {
        calc_label_y(icon_size, false, true, scale) + scale(label_height(false, true))
    } else {
        icon_bottom
    };
    icon_bottom.max(label_bottom) + scale(ICON_LISTBOX_MARGIN)
}

/// リストボックスを見せるか。既定は複数件のときだけだが、条件付き削除（#2240）の見出し
/// （`summary` が `Some`）が付いているときは 1 件でも見せる——見出しの件数と食い違わないよう、
/// 相対表記（`rel_dir\name`）を並べて示す。
fn show_listbox(item_count: usize, has_summary: bool) -> bool {
    has_summary || item_count > 1
}

fn calc_button_area_top(
    icon_size: i32,
    multi: bool,
    has_summary: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    if multi {
        calc_listbox_y(icon_size, has_summary, scale)
            + scale(LISTBOX_HEIGHT)
            + scale(LISTBOX_BUTTON_MARGIN)
    } else {
        scale(ICON_Y) + icon_size + scale(ICON_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(
    icon_size: i32,
    multi: bool,
    has_summary: bool,
    scale: &impl Fn(i32) -> i32,
) -> i32 {
    calc_button_area_top(icon_size, multi, has_summary, scale)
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
    /// 条件付き削除（#2240）の見出し。`Some` なら既定の見出しの代わりに出す。
    summary: Option<String>,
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
        summary: Option<&str>,
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<(i32, HWND)> {
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let has_summary = summary.is_some();

        // 警告アイコン（アイコンサイズは GetSystemMetricsForDpi(SM_CXICON, dpi) に基づく）
        let (icon_ctrl, icon_size) = DialogHelper::create_icon_control(window, IDI_WARNING, dpi)?;

        // ラベル（アイコンと垂直センター揃え）。`summary` があれば既定の見出しより優先する
        // （条件付き削除, #2240）。
        let label_text = match (summary, permanent, items.len() == 1) {
            (Some(summary), _, _) => summary.to_string(),
            (None, false, true) => {
                crate::fl!("confirmation-delete-single", name = items[0].as_str())
            }
            (None, false, false) => {
                crate::fl!("confirmation-delete-multiple", count = items.len())
            }
            (None, true, true) => crate::fl!(
                "confirmation-delete-permanent-single",
                name = items[0].as_str()
            ),
            (None, true, false) => crate::fl!(
                "confirmation-delete-permanent-multiple",
                count = items.len()
            ),
        };
        // 見出し（条件付き削除, #2240）は**読み取り専用の複数行 EDIT**にする。保存したフィルターの
        // 名前と条件式に長さの上限は無く、固定高の STATIC では後半が静かに切れて条件全体を読め
        // なくなる（PR#2242 レビュー P2）。EDIT なら溢れた分はスクロールで読め、選んでコピーも
        // できる。件数は文の頭に置いてあるので、スクロールしなくても必ず見える。
        let label = ControlBuilder::new(window, dpi).text(&label_text);
        let label = if has_summary {
            label
                .class(w!("EDIT"))
                .style(
                    WS_CHILD
                        | WS_VISIBLE
                        | WS_VSCROLL
                        | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
                )
                .no_tab_stop(NoTabStop::ReadOnlyText)
        } else {
            label
        };
        label
            .rect_raw(
                calc_label_x(icon_size, &scale),
                calc_label_y(icon_size, permanent, has_summary, &scale),
                calc_label_width(icon_size, &scale),
                scale(label_height(permanent, has_summary)),
            )
            .id(ID_LABEL)
            .build()?;

        // リストボックス（[`show_listbox`] のときだけ表示: それ以外は WS_VISIBLE を付けない /
        // LBS_NOSEL=0x4000）
        let listbox_style = if show_listbox(items.len(), has_summary) {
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
                calc_listbox_y(icon_size, has_summary, &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
            )
            .id(ID_LISTBOX)
            .build()?;

        // リストボックスへ項目を追加。条件付き削除（見出しあり）だけは [`LISTBOX_ITEM_CAP`] を
        // 超えたら末尾を「ほか N 件」にする——通常の削除は利用者が選んだ件数そのものなので、
        // 並べ方を変えない。
        let rows = if has_summary {
            capped_items(items, LISTBOX_ITEM_CAP)
        } else {
            items.to_vec()
        };
        for item in &rows {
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
                calc_listbox_y(icon_size, has_summary, &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
                false,
            );
        }

        // OK / Cancel ボタン（右揃え）
        let button_area_top = calc_button_area_top(
            icon_size,
            show_listbox(items.len(), has_summary),
            has_summary,
            &scale,
        );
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
        let summary = self.summary.clone();
        match unsafe {
            Self::create_controls(
                window,
                &items,
                self.permanent,
                summary.as_deref(),
                h_font,
                dpi,
            )
        } {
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
                    calc_label_y(
                        new_icon_size,
                        self.permanent,
                        self.summary.is_some(),
                        &scale,
                    ),
                    calc_label_width(new_icon_size, &scale),
                    scale(label_height(self.permanent, self.summary.is_some())),
                    true,
                );
            }

            // リストボックスを再配置（フォント適用済みのため正しい new_dpi アイテム高さで自動丸め）
            if let Ok(listbox) = GetDlgItem(Some(window), ID_LISTBOX) {
                let _ = MoveWindow(
                    listbox,
                    scale(20),
                    calc_listbox_y(new_icon_size, self.summary.is_some(), &scale),
                    scale(360),
                    scale(LISTBOX_HEIGHT),
                    true,
                );
            }

            // OK / Cancel ボタンを再配置
            let multi = show_listbox(self.items.len(), self.summary.is_some());
            let button_area_top =
                calc_button_area_top(new_icon_size, multi, self.summary.is_some(), &scale);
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

    /// 閉じるのは OK / キャンセル（Esc の `IDCANCEL` を含む）だけ。
    ///
    /// 以前は id を見ずにどの `WM_COMMAND` でも閉じていた。STATIC の見出しと `LBS_NOTIFY` の無い
    /// 一覧しか無かった頃は通知が飛ばず表に出なかったが、条件付き削除（#2240）の見出しは
    /// スクロールできる EDIT で、スクロール（`EN_VSCROLL`）やクリック（`EN_SETFOCUS`）の通知が
    /// 届くたびに**キャンセル扱いで閉じていた**（実機で再現）。長い条件を読もうとすると確認が
    /// 消える。
    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if !is_closing_command(id) {
            return LRESULT(0);
        }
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
            show_listbox(self.items.len(), self.summary.is_some()),
            self.summary.is_some(),
            &scale,
        ))
    }
}

/// この `WM_COMMAND` の id でダイアログを閉じるか（OK / キャンセルだけ）。
fn is_closing_command(id: i32) -> bool {
    use crate::presentation::constants::id as const_id;
    id == const_id::ID_OK || id == const_id::ID_CANCEL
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

/// リストボックスに並べる行を `cap` 件までに抑える（条件付き削除, #2240）。
///
/// 条件付き削除は対象がフォルダー配下の全ファイルに及びうるため、件数に上限を置かないと
/// リストボックスへ数万行を積むことになる。超えた分は最後の行を「…ほか N 件」に差し替えて
/// 件数だけ伝える——超過分の名前は確認の役に立たない。
fn capped_items(items: &[String], cap: usize) -> Vec<String> {
    if items.len() <= cap {
        return items.to_vec();
    }
    let mut shown: Vec<String> = items[..cap].to_vec();
    let remaining = items.len() - cap;
    shown.push(crate::fl!("confirmation-delete-more", count = remaining));
    shown
}

/// リストボックスへ並べる行の上限件数。
const LISTBOX_ITEM_CAP: usize = 500;

impl DeleteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(
        &self,
        items: &[String],
        h_font: HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        let class_name = w!("NextFilerDeleteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(
            icon_size,
            show_listbox(items.len(), summary.is_some()),
            summary.is_some(),
            &scale,
        );

        let state = Rc::new(RefCell::new(DialogState {
            result: false,
            items: display_items(items),
            permanent,
            summary: summary.map(str::to_string),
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
    use super::{
        ID_LABEL, ID_LISTBOX, LISTBOX_ITEM_CAP, calc_label_y, calc_listbox_y, capped_items,
        display_items, is_closing_command, label_height,
    };

    /// #2240: 閉じるのは OK / キャンセルだけ。見出しの EDIT が送る通知（`EN_VSCROLL` /
    /// `EN_SETFOCUS`、id は見出し自身）で閉じてはいけない。
    ///
    /// 落ちる条件: id を見ずにどの `WM_COMMAND` でも閉じる（スクロールで確認が消える）。
    #[test]
    fn only_ok_and_cancel_close_the_dialog() {
        use crate::presentation::constants::id as const_id;
        assert!(is_closing_command(const_id::ID_OK));
        assert!(is_closing_command(const_id::ID_CANCEL));
        assert!(!is_closing_command(ID_LABEL));
        assert!(!is_closing_command(ID_LISTBOX));
    }
    use crate::presentation::dialogs::dialog_helper::scale_to_dpi;

    /// #2240: ラベルはクライアント領域の上に出ず、リストボックスへ食い込まない。
    ///
    /// 条件付き削除の見出しはアイコンより高いので、センター揃えのままだと上端が負になって
    /// 1 行目（件数）が切れ、下端がリストボックスに重なる（セルフレビュー high）。
    /// 96 / 144 / 192 DPI とそれぞれのアイコン寸法で、見出しの有無と恒久削除の組み合わせを縛る。
    #[test]
    fn the_label_stays_inside_and_above_the_list() {
        for (dpi, icon_size) in [(96, 32), (144, 48), (192, 64)] {
            let scale = |v: i32| scale_to_dpi(v, dpi);
            for (permanent, has_summary) in [(false, false), (true, false), (false, true)] {
                let top = calc_label_y(icon_size, permanent, has_summary, &scale);
                let bottom = top + scale(label_height(permanent, has_summary));
                assert!(
                    top >= 0,
                    "dpi={dpi} permanent={permanent} summary={has_summary}: 上端 {top}"
                );
                assert!(
                    bottom <= calc_listbox_y(icon_size, has_summary, &scale),
                    "dpi={dpi} permanent={permanent} summary={has_summary}: 下端 {bottom} がリストに重なる"
                );
            }
        }
    }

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

    /// 上限以下なら 1 件も削らない（#2240）。
    #[test]
    fn capped_items_leaves_short_lists_untouched() {
        let items: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
        assert_eq!(capped_items(&items, 500), items);
    }

    /// 上限を超えたら 500 行＋「ほか N 件」の 1 行に収める（#2240）。
    ///
    /// 落ちる条件: 行数が 501 でない、または超過分の名前がそのまま残る。
    #[test]
    fn capped_items_caps_long_lists_with_a_summary_row() {
        let items: Vec<String> = (0..(LISTBOX_ITEM_CAP + 37))
            .map(|i| format!("f{i}"))
            .collect();
        let shown = capped_items(&items, LISTBOX_ITEM_CAP);
        assert_eq!(
            shown.len(),
            LISTBOX_ITEM_CAP + 1,
            "500 行＋案内の 1 行のはず"
        );
        assert_eq!(&shown[..LISTBOX_ITEM_CAP], &items[..LISTBOX_ITEM_CAP]);
        assert!(
            !shown[LISTBOX_ITEM_CAP].is_empty(),
            "末尾は「ほか N 件」の案内行のはず"
        );
    }
}
