//! 操作ログの画面（#1449、メニューバー「ツール > 操作ログ」／コマンドパレット `operation-log`）。
//!
//! 永続操作ログ（`operation_log.jsonl`）の記録を「時刻 / 種別 / 経緯 / 結果 / 対象」で新しい順に
//! 並べ、選んだ行の宛先・フルパス・エラー本文を下の詳細へ出す。検索欄は一覧の列と詳細の全文
//! （フルパスを含む）に当たる——「消えたファイルの行方」を名前やフォルダーで引くための画面。
//! ［エクスポート］は**いま表示している行**をテキストファイルへ書き出す。
//!
//! 行・検索・エクスポート本文の組み立ては
//! [`operation_log`](crate::presentation::components::operation_log) の純関数が持つ。ここは
//! Win32 のコントロールの配線だけで、ログそのものには手を触れない（読むだけ）。
//!
//! 行は開いた時点の写しで、モーダルの間に完了したジョブは載らない（通知履歴 #1411 と同じ判断。
//! 次に開けば出る）。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_DELETEALLITEMS, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
    LVN_ITEMCHANGED, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::presentation::components::operation_log::{LogRow, export_text, filter_indices};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_DETAIL: i32 = 102;
const ID_BTN_EXPORT: i32 = 103;
const ID_SEARCH_LABEL: i32 = 104;
const ID_SEARCH: i32 = 105;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける。
/// Enter は既定ボタンを引けずに `IDOK` で届く（`notification_history_dialog` の doc を参照）ので、
/// `on_command` は [`id::ID_OK`] も閉じる側で受ける。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// 選択の取り直し（投函してまとめる。`virtual_trash_dialog` と同じ）。
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// レイアウト（96 DPI 基準）。幅は通知履歴・仮想ごみ箱に揃える——**広げて解決しない**
// （#643 が 880 まで広げて 150% の実機で画面外へはみ出した）。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const SEARCH_Y: i32 = 14;
const SEARCH_H: i32 = 22;
const SEARCH_LABEL_W: i32 = 70;
const SEARCH_X: i32 = MARGIN_H + SEARCH_LABEL_W + 6;
const SEARCH_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H - SEARCH_X;
const LIST_Y: i32 = SEARCH_Y + SEARCH_H + 8;
const LIST_H: i32 = 230;
const DETAIL_Y: i32 = LIST_Y + LIST_H + 8;
const DETAIL_H: i32 = 130;
const SUMMARY_Y: i32 = DETAIL_Y + DETAIL_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// [`DialogHelper::calc_right_aligned_buttons`] と同じ値（`notification_history_dialog` の doc）。
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「時刻 / 種別 / 経緯 / 結果 / 対象」の初期幅。時刻は固定長、種別・経緯・結果は短い語なので、
/// 余りを対象へ回す。合計を [`CONTENT_W`] より少し小さくしてあるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 5] = [150, 100, 70, 90, 315];

struct DialogState {
    /// 開いた時点の全行（新しい順）。
    rows: Vec<LogRow>,
    /// いま一覧に出している行の `rows` での添字（検索で絞った結果）。
    shown: Vec<usize>,
    /// いま詳細の EDIT に出している本文。同じなら書き直さない（`job_list_dialog` と同じ理由——
    /// `WM_SETTEXT` のたびに EDIT の中で選んでいた範囲が消える）。
    shown_detail: String,
    h_font: HFONT,
    dpi: u32,
    refresh_posted: bool,
    /// エクスポートの結果など、件数の代わりに出す一言。検索し直したら消す。
    notice: Option<String>,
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

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("operation-log-search-label"))
            .rect(MARGIN_H, SEARCH_Y + 3, SEARCH_LABEL_W, ROW_H)
            .id(ID_SEARCH_LABEL)
            .build()?;
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（#985）。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .rect(SEARCH_X, SEARCH_Y, SEARCH_W, SEARCH_H)
            .id(ID_SEARCH)
            .build()?;

        // 1 行ずつ詳細を見る画面なので単一選択。
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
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
                    crate::fl!("operation-log-col-time"),
                    crate::fl!("operation-log-col-operation"),
                    crate::fl!("operation-log-col-origin"),
                    crate::fl!("operation-log-col-outcome"),
                    crate::fl!("operation-log-col-target"),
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

        // 詳細は**読み取り専用の EDIT**（`job_list_dialog` と同じ理由——パスを選んでコピーでき、
        // 数百行あってもスクロールできる）。`ES_WANTRETURN` は付けない（Enter は閉じる側へ）。
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            )
            .rect(MARGIN_H, DETAIL_Y, CONTENT_W, DETAIL_H)
            .id(ID_DETAIL)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        // 右詰めで［エクスポート］［閉じる］。既定ボタンは閉じる側。
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("operation-log-export"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_EXPORT)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[1],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            // 帯のボタンは矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_SEARCH_LABEL,
                ID_SEARCH,
                ID_LISTVIEW,
                ID_DETAIL,
                ID_SUMMARY,
                ID_BTN_EXPORT,
                ID_BTN_CLOSE,
            ],
            self.h_font,
        );
        Ok(())
    }

    /// 検索語で絞り直し、一覧を貼り直す。選択と詳細は空に戻る。
    fn apply_filter(&mut self, window: HWND, query: &str) {
        self.shown = filter_indices(&self.rows, query);
        self.fill_list(window);
        self.notice = None;
        self.update_summary(window, query);
        self.update_detail(window);
    }

    fn fill_list(&self, window: HWND) {
        // SAFETY: `window` の子として作った ListView へ行を挿す。
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row_index, &index) in self.shown.iter().enumerate() {
                let item = &self.rows[index];
                for (col_index, text) in [
                    &item.time,
                    &item.operation,
                    &item.origin,
                    &item.outcome,
                    &item.target,
                ]
                .iter()
                .enumerate()
                {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut lvitem = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row_index as i32,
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

    fn update_summary(&self, window: HWND, query: &str) {
        // 0 件は「まだ何も記録していない」と「検索で外れた」を分けて出す。
        let summary = if let Some(notice) = &self.notice {
            notice.clone()
        } else if self.rows.is_empty() {
            crate::fl!("operation-log-empty")
        } else if self.shown.is_empty() {
            crate::fl!("operation-log-no-match")
        } else if query.trim().is_empty() {
            crate::fl!("operation-log-summary", count = self.rows.len())
        } else {
            crate::fl!(
                "operation-log-summary-filtered",
                shown = self.shown.len(),
                total = self.rows.len()
            )
        };
        set_text(window, ID_SUMMARY, &summary);
    }

    /// 選ばれている行の詳細を EDIT へ出す。選択が無ければ空にする。
    fn update_detail(&mut self, window: HWND) {
        let detail = selected_row(window)
            .and_then(|row| self.shown.get(row))
            .map(|&index| self.rows[index].detail.clone())
            .unwrap_or_default();
        if detail == self.shown_detail {
            return;
        }
        set_text(window, ID_DETAIL, &detail);
        self.shown_detail = detail;
    }

    /// いま表示している行をテキストファイルへ書き出す。結果は件数の行で知らせる。
    ///
    /// 保存ダイアログ（`IFileSaveDialog::Show`）は OS の中でメッセージを回すが、この窓の
    /// `wnd_proc` は再入時に状態を借りられなければ既定処理へ倒す（`dialog_wnd_proc` の
    /// `try_borrow_mut`）ので、`&mut self` を握ったまま開いてよい。`WindowState` はこの画面の
    /// どこからも借りていない（開く前に写しを取ってある）。
    fn export(&mut self, window: HWND) {
        use crate::presentation::dialogs::export_list_dialog::{SaveFileSpec, choose_save_path};

        let default_name = format!(
            "operation-log-{}.txt",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let Some(path) = choose_save_path(
            window,
            &SaveFileSpec {
                title: &crate::fl!("operation-log-export-title"),
                filter_label: &crate::fl!("operation-log-export-filter"),
                filter_spec: "*.txt",
                extension: "txt",
                default_name: &default_name,
            },
        ) else {
            return;
        };
        let rows: Vec<&LogRow> = self.shown.iter().map(|&i| &self.rows[i]).collect();
        // メモ帳以外のエディターでも文字コードを取り違えないよう BOM を付ける。
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(export_text(&rows).as_bytes());
        let notice = match std::fs::write(&path, bytes) {
            Ok(()) => crate::fl!(
                "operation-log-export-done",
                count = rows.len(),
                path = path.display().to_string()
            ),
            Err(e) => {
                log::warn!("failed to export the operation log: {e}");
                crate::fl!("operation-log-export-failed", error = e.to_string())
            }
        };
        self.notice = Some(notice);
        let query = get_text(window, ID_SEARCH);
        self.update_summary(window, &query);
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.apply_filter(window, "");
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, code: u32) -> LRESULT {
        match ctrl_id {
            // 1 文字ごとに絞り直す。照合は行を組むときに作った小文字の全文（`LogRow`）に当てるので
            // 打鍵ごとに全行を組み直さない。ListView の貼り直しは行数に比例する——既定の 1000 件
            // では軽いが、保持件数を上限（100000）近くまで上げると打鍵ごとに目に見えて待つ。
            ID_SEARCH if code == EN_CHANGE => {
                let query = get_text(window, ID_SEARCH);
                self.apply_filter(window, &query);
            }
            ID_BTN_EXPORT => self.export(window),
            ID_BTN_CLOSE | id::ID_OK => DialogHelper::restore_parent_and_close(window),
            _ => {}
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
        if message == WM_REFRESH_SELECTION {
            self.refresh_posted = false;
            self.update_detail(window);
            return Some(LRESULT(0));
        }
        // ListView の選択変更は WM_NOTIFY でしか届かない。
        if message == WM_NOTIFY {
            // SAFETY: WM_NOTIFY の lParam は送り手の NMHDR を指す。
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGED {
                // SAFETY: LVN_ITEMCHANGED の lParam は NMLISTVIEW を指す。
                let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                let selection_changed = change.uChanged.contains(LVIF_STATE)
                    && ((change.uOldState ^ change.uNewState) & LVIS_SELECTED.0) != 0;
                // 選択の移動は「外れた行」と「選ばれた行」の 2 通を送ってくるので、取り直しは
                // 投函して 1 回にまとめる。
                if selection_changed && !self.refresh_posted {
                    self.refresh_posted = true;
                    // SAFETY: 自分の窓へ投函するだけ。
                    unsafe {
                        let _ =
                            PostMessageW(Some(window), WM_REFRESH_SELECTION, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// ListView で選ばれている行（単一選択）。
fn selected_row(window: HWND) -> Option<usize> {
    // SAFETY: `window` の子の ListView へ問い合わせるだけ。
    unsafe {
        let lv = GetDlgItem(Some(window), ID_LISTVIEW).ok()?;
        let index = SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
        .0;
        (index >= 0).then_some(index as usize)
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    // SAFETY: 子コントロールの文字列を、長さぶんの領域へ読むだけ。
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// 操作ログの画面を開く（モーダル）。行は開いた時点の写し（新しい順）。
pub fn show(parent: HWND, rows: Vec<LogRow>, h_font: HFONT) {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        shown: Vec::new(),
        shown_detail: String::new(),
        h_font,
        dpi,
        refresh_posted: false,
        notice: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerOperationLogDialog"),
        title: &crate::fl!("operation-log-title"),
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
            log::error!("failed to create the operation log dialog: {e}");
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

    /// ボタンがクライアント領域からはみ出さないこと（`notification_history_dialog` と同じ検査）。
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 2, dpi);
            assert_eq!(xs.len(), 2);
            assert!(xs[0] >= 0, "{dpi} DPI: 左のボタンがはみ出している");
            assert!(
                xs[0] + width <= xs[1],
                "{dpi} DPI: ボタンどうしが重なっている"
            );
            assert!(
                xs[1] + width <= client,
                "{dpi} DPI: ボタンがクライアント右端 {client} をはみ出している"
            );
        }
    }

    /// 列の合計幅がリストの幅を超えないこと（超えると初期表示で横スクロールバーが出る）。
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "列の合計 {total}px がリストの幅 {CONTENT_W}px を超えている"
        );
    }

    /// 縦に積む要素が上から順に重ならず、ボタン帯までクライアント内に収まること。DPI ごとに
    /// スケール後の値で見る（段ごとの切り捨てで食い込むことがある）。
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let bottom = |y: i32, h: i32| s(y, dpi) + s(h, dpi);
            assert!(
                bottom(SEARCH_Y, SEARCH_H) <= s(LIST_Y, dpi),
                "{dpi}: 検索欄"
            );
            assert!(bottom(LIST_Y, LIST_H) <= s(DETAIL_Y, dpi), "{dpi}: 一覧");
            assert!(
                bottom(DETAIL_Y, DETAIL_H) <= s(SUMMARY_Y, dpi),
                "{dpi}: 詳細"
            );
            assert!(
                bottom(SUMMARY_Y, ROW_H) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi}: 件数の行"
            );
            assert!(
                bottom(BUTTON_Y, BUTTON_H) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi}: ボタン"
            );
            assert!(
                s(SEARCH_X, dpi) + s(SEARCH_W, dpi) <= s(DIALOG_CLIENT_WIDTH, dpi),
                "{dpi}: 検索欄が右へはみ出している"
            );
        }
    }
}
