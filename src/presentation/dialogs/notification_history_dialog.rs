//! 通知履歴の一覧（#1411、メニューバー「ツール > 通知履歴」／コマンドパレット）。
//!
//! トーストは既定 3 秒で消えるので、見逃した通知を後から確かめる手段がなかった。ここは
//! [`NotificationHistory`] に溜まった直近の通知を「時刻 / 種別 / 内容」で新しい順に出す
//! 読むだけの画面で、履歴そのものには手を触れない。
//!
//! 行の組み立ては [`history_rows`] という純粋関数へ落としてある（`transfer_report_dialog` /
//! `sync_preview_dialog` / `file_verify_dialog` と同じ形）。Win32 のコントロールを作らずに
//! 並びと書式をユニットテストで押さえられる。
//!
//! **何が履歴に載らないか**は [`notification_history`](crate::presentation::components::notification_history)
//! のモジュールコメントを参照。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::notification_history::{
    HistoryRow, KindLabels, NotificationHistory, history_rows,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける
/// （`about_dialog` と同じ扱い）。
///
/// `BS_DEFPUSHBUTTON` を付けても **Enter がこの id で届くとは限らない**。カスタムクラスの窓は
/// `DM_GETDEFID` に答えないので、`IsDialogMessageW` は既定ボタンを引けず `IDOK` へ倒す
/// （ボタン自身にフォーカスがあるときだけ `IDCANCEL` が届く）。読むだけの画面で Enter が
/// 何も起こさないのは不親切なので、`on_command` は [`id::ID_OK`] も閉じる側で受ける。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// レイアウト（96 DPI 基準）。幅は `transfer_report_dialog` / `file_verify_dialog` に揃える
// ——**広げて解決しない**（#643 が 880 まで広げて 150% の実機で画面外へはみ出した）。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// ボタンの幅。**位置を決める [`DialogHelper::calc_right_aligned_buttons`] と同じ値でなければ
/// ならない**ので、そちらの [`BUTTON_WIDTH`] をそのまま使う（独自の値を置いた
/// `transfer_report_dialog` は 144 DPI の実機でボタンが 3px はみ出していた）。
///
/// [`BUTTON_WIDTH`]: crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「時刻 / 種別 / 内容」の初期幅。
///
/// 時刻は `2026/08/30 09:05:07` 固定長、種別は 1 語なので、余りはすべて内容へ回す
/// ——トーストの本文は 320px 幅に折り返して読み切れる長さ（最大 8 行）の短文だが、それでも列の中では
/// いちばん長い。合計を [`CONTENT_W`] より少し小さくしてあるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 3] = [150, 90, 490];

struct DialogState {
    rows: Vec<HistoryRow>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        // SAFETY: コモンコントロールの初期化。多重呼び出しは無害。
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // チェックボックスは付けない——ここから起こせる操作は無く、読むだけの一覧なので。
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        // SAFETY: 直前に作った ListView へ初期化のメッセージを送る。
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
                let cols = [
                    crate::fl!("notification-history-col-time"),
                    crate::fl!("notification-history-col-kind"),
                    crate::fl!("notification-history-col-message"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(COL_WIDTHS[index], dpi),
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    SendMessageW(
                        lv,
                        LVM_INSERTCOLUMNW,
                        Some(WPARAM(index)),
                        Some(LPARAM(&mut col as *mut _ as isize)),
                    );
                }
            }
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 1, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_BTN_CLOSE],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        // SAFETY: `window` の子として作った ListView へ行を挿す。
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, item) in self.rows.iter().enumerate() {
                for (col_index, text) in [&item.time, &item.kind, &item.message].iter().enumerate()
                {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut lvitem = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row as i32,
                        iSubItem: col_index as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        cchTextMax: wide.len() as i32,
                        ..Default::default()
                    };
                    let msg = if col_index == 0 {
                        LVM_INSERTITEMW
                    } else {
                        LVM_SETITEMW
                    };
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut lvitem as *mut _ as isize)),
                    );
                }
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        // 0 件は「まだ何も出ていない」と「壊れて出せていない」の区別が付かないので、
        // 件数ではなく専用の文言を出す。
        let summary = if self.rows.is_empty() {
            crate::fl!("notification-history-empty")
        } else {
            crate::fl!("notification-history-summary", count = self.rows.len())
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        // `Esc` は `IDCANCEL`、`Enter` は `IDOK`（[`ID_BTN_CLOSE`] の doc を参照）。
        // 読むだけの画面なのでどちらも閉じるだけ。
        if ctrl_id == ID_BTN_CLOSE || ctrl_id == id::ID_OK {
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// 履歴から表示行を組む。種別の文言は**呼ぶたびに**現在のロケールで解決する（#1652）。
///
/// [`show`] と分けてあるのは、**履歴の借用をモーダルループへ持ち込まないため**。`show` が
/// `&NotificationHistory` を受け取る形だと、その借用は `run_modal_loop` の中まで生き続ける
/// 一方、ループ中に届く `AppMessage` が `GWLP_USERDATA` から `&mut WindowState` を作り直して
/// `ToastManager::show()` → `history.push()` を走らせうる（＝同じ `VecDeque` へ `&` と `&mut`
/// が同時に立つ）。呼び出し側でここを通して所有値にしてから開けば、その重なりが構造的に消える。
pub fn rows_for(history: &NotificationHistory) -> Vec<HistoryRow> {
    history_rows(
        history,
        &KindLabels {
            info: &crate::fl!("notification-kind-info"),
            success: &crate::fl!("notification-kind-success"),
            warning: &crate::fl!("notification-kind-warning"),
            error: &crate::fl!("notification-kind-error"),
        },
    )
}

/// 通知履歴の一覧を開く（モーダル）。
///
/// 行は開いた時点の写し（[`rows_for`]）で、モーダルの間に新しいトーストが出ても伸びない
/// ——目の前の一覧が勝手に動くほうが読みづらい。次に開けば最新の状態になる。
pub fn show(parent: HWND, rows: Vec<HistoryRow>, h_font: HFONT) {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState { rows, h_font, dpi }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerNotificationHistoryDialog"),
        title: &crate::fl!("notification-history-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        ex_style: WINDOW_EX_STYLE::default(),
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    });
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => {
            log::error!("通知履歴の一覧を作成できませんでした: {e}");
            // SAFETY: `register_and_create_window` が失敗した場合、所有権は移っていない。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: モーダルループを抜けた時点でウィンドウは破棄済み。ここで所有権を回収する。
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **ボタンがクライアント領域からはみ出さないこと。**
    ///
    /// 位置は [`DialogHelper::calc_right_aligned_buttons`] が決め、描画の幅は [`BUTTON_W`] が
    /// 決める——幅を 2 か所に持つと値がずれた瞬間に静かに壊れる（`transfer_report_dialog` が
    /// 独自の 110 を置いていて 144 DPI の実機で 3px はみ出した実績がある）。文字は切れない
    /// ので、**文言の長さを測るテストでは捕まらない**。
    #[test]
    fn the_close_button_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 1, dpi);
            assert_eq!(xs.len(), 1);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: ボタンがクライアント左端より外に出ている（x={}）",
                xs[0]
            );
            assert!(
                xs[0] + width <= client,
                "{dpi} DPI: ボタンがクライアント右端 {client} を {} はみ出している",
                xs[0] + width - client
            );
        }
    }

    /// 列の合計幅がリストの幅を超えないこと。超えると初期表示で横スクロールバーが出て、
    /// いちばん読みたい「内容」の右端が隠れる。
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "列の合計 {total}px がリストの幅 {CONTENT_W}px を超えている"
        );
    }

    /// 縦に積む要素が上から順に重ならず、ボタン帯までクライアント内に収まること。
    ///
    /// **DPI ごとにスケール後の値で見る。** 96 基準の定数だけを比べると式が定数畳み込みで
    /// 潰れて何も測らない一方、実機で効くのは `scale_to_dpi` を通した後の値で、そこには
    /// 段ごとの切り捨てが入る（`transfer_report_dialog` の 3px はみ出しはこの丸めで出た）。
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(
                s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(SUMMARY_Y, dpi),
                "{dpi} DPI: 一覧がサマリー行へ食い込んでいる"
            );
            assert!(
                s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi} DPI: サマリー行がボタン帯へ食い込んでいる"
            );
            assert!(
                s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi),
                "{dpi} DPI: ボタンが帯の上辺より上に出ている"
            );
            assert!(
                s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi} DPI: ボタンがクライアント下端をはみ出している"
            );
        }
    }
}
