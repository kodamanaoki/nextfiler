//! 取り消し履歴の一覧（#1463、編集メニュー「取り消し履歴」／コマンドパレット `undo-history`）。
//!
//! `Z` は直前の操作しか戻さない。ここは取り消せる操作を「時刻 / 操作 / 対象 / 場所 / 状態」で
//! 新しい順に並べ、**選んだ段だけ**を取り消す入口になる（複数選択可）。後の操作が同じ項目を
//! 変えている段は、その後の操作も一緒に選ばないと取り消せない——規則は
//! [`selective`](crate::presentation::windows::window_state::undo_controller::selective) が持ち、
//! この画面は選択の判定（[`selection_verdict`]）を要約行とボタンへ映すだけ。
//!
//! 画面は**選んだ段の id を返すだけ**で、履歴には触れない。取り消すかどうかは閉じた後に
//! 呼び出し側が履歴を id で引き直して決める（モーダルの間にジョブが完了して履歴が動いても、
//! 見たものと違う段を取り消さないため）。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVN_ITEMCHANGED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_DBLCLK, NMHDR,
    NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, GetDlgItem, PostMessageW, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_DISABLED, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::undo_history::{
    RowStatus, SelectionVerdict, UndoHistoryLabels, UndoHistoryRow, history_rows, selection_verdict,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic;
use crate::presentation::windows::window_state::undo_controller::HistoryEntry;

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_BTN_UNDO: i32 = 102;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// 選択の取り直し（投函してまとめる。`on_message` の `LVN_ITEMCHANGED` を参照）。この窓だけが
/// 受けるので、他の窓の `WM_APP` 系と衝突しない。
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// レイアウト（96 DPI 基準）。幅は `notification_history_dialog` に揃える——**広げて解決しない**
// （#643 が 880 まで広げて 150% の実機で画面外へはみ出した）。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// 位置を決める [`DialogHelper::calc_right_aligned_buttons`] と同じ幅（`notification_history_dialog`
/// の同名定数の doc を参照）。
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「時刻 / 操作 / 対象 / 場所 / 状態」の初期幅。時刻は `09:05:07` 固定長。合計を
/// [`CONTENT_W`] より少し小さくしてあるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 5] = [70, 110, 220, 220, 110];

struct DialogState {
    rows: Vec<UndoHistoryRow>,
    h_font: HFONT,
    dpi: u32,
    /// 今の選択（`rows` の添字）。選択の変更通知で取り直す。
    selected: Vec<usize>,
    /// 選択の取り直しを投函済みか（[`WM_REFRESH_SELECTION`]）。
    refresh_posted: bool,
    /// ［取り消す］で確定した段の id。閉じた後に呼び出し側へ返す。
    result: Option<Vec<u64>>,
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
        // 複数選択（`LVS_SINGLESEL` を付けない）。阻害元と一緒に選ぶ使い方が前提。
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
                    crate::fl!("undo-history-col-time"),
                    crate::fl!("undo-history-col-operation"),
                    crate::fl!("undo-history-col-target"),
                    crate::fl!("undo-history-col-location"),
                    crate::fl!("undo-history-col-status"),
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

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        // ［取り消す］は選ぶまで無効。既定ボタンは［閉じる］に置く——何も選んでいない・取り消せない
        // 選択のときの Enter は何もしない。取り消せる選択での Enter は取り消す（`on_command` の
        // `ID_OK` の腕。一覧で選んでから Enter を押すのは取り消す意図なので）。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("undo-history-button-undo"))
            .style(WS_CHILD | WS_VISIBLE | WS_DISABLED | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_UNDO)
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
            // 帯の 2 個目は矢印キーで隣へ移れるよう同じ群に置く（#1697）。
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_BTN_UNDO, ID_BTN_CLOSE],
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
                let status = status_text(item.status);
                let cells = [
                    &item.time,
                    &item.operation,
                    &item.target,
                    &item.location,
                    &status,
                ];
                for (col_index, text) in cells.iter().enumerate() {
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

    /// ListView の選択を取り直し、要約行と［取り消す］の有効状態へ映す。
    fn refresh_selection(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        let verdict = selection_verdict(&self.rows, &self.selected);
        let summary = if self.rows.is_empty() {
            crate::fl!("undo-history-empty")
        } else {
            summary_text(&self.rows, &verdict)
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。子窓は `window` が作ったもの。
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_UNDO) {
                let _ = EnableWindow(btn, matches!(verdict, SelectionVerdict::Ready { .. }));
            }
        }
    }

    /// 今の選択が取り消せるなら id を控えて閉じる。取り消せない選択では何もしない
    /// （ボタンは無効だが、Enter とダブルクリックはボタンを通らずにここへ来る）。
    fn confirm(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        if !matches!(
            selection_verdict(&self.rows, &self.selected),
            SelectionVerdict::Ready { .. }
        ) {
            return;
        }
        self.result = Some(self.selected.iter().map(|&r| self.rows[r].id).collect());
        DialogHelper::restore_parent_and_close(window);
    }
}

/// ListView の選択行を上から順に集める。
fn selected_rows(window: HWND) -> Vec<usize> {
    let mut rows = Vec::new();
    // SAFETY: `window` の子の ListView へ問い合わせるだけ。
    unsafe {
        let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
            return rows;
        };
        let mut index: isize = -1;
        loop {
            index = SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(index as usize)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0;
            if index < 0 {
                break;
            }
            rows.push(index as usize);
        }
    }
    rows
}

fn status_text(status: RowStatus) -> String {
    match status {
        RowStatus::Ready => crate::fl!("undo-history-status-ready"),
        RowStatus::NotReversible => crate::fl!("undo-history-status-not-reversible"),
        RowStatus::Blocked => crate::fl!("undo-history-status-blocked"),
    }
}

/// 要約行で操作を指す名前。対象があれば添える（同じ種別の行が並ぶと操作名だけでは指せない）。
fn row_label(row: &UndoHistoryRow) -> String {
    if row.target.is_empty() {
        row.operation.clone()
    } else {
        format!("{}: {}", row.operation, row.target)
    }
}

fn summary_text(rows: &[UndoHistoryRow], verdict: &SelectionVerdict) -> String {
    match verdict {
        SelectionVerdict::NoneSelected => crate::fl!("undo-history-summary-none"),
        SelectionVerdict::Ready { count } => {
            crate::fl!("undo-history-summary-ready", count = count.to_owned())
        }
        SelectionVerdict::NotReversible { row } => crate::fl!(
            "undo-history-summary-not-reversible",
            operation = row_label(&rows[*row])
        ),
        SelectionVerdict::BlockedBy { row, by } => crate::fl!(
            "undo-history-summary-blocked",
            operation = row_label(&rows[*row]),
            by = row_label(&rows[*by])
        ),
        SelectionVerdict::BlockedByIrreversible { row, by } => crate::fl!(
            "undo-history-summary-blocked-irreversible",
            operation = row_label(&rows[*row]),
            by = row_label(&rows[*by])
        ),
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // Enter は既定ボタンを引けずに `IDOK` で届く（`notification_history_dialog` の
            // `ID_BTN_CLOSE` の doc）。一覧で選んで Enter を押したなら取り消す意図なので、
            // 取り消せる選択のときだけ確定する。取り消せない選択では何もしない。
            ID_BTN_UNDO | id::ID_OK => self.confirm(window),
            ID_BTN_CLOSE => DialogHelper::restore_parent_and_close(window),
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
            self.refresh_selection(window);
            return Some(LRESULT(0));
        }
        // ListView の選択変更とダブルクリックは WM_NOTIFY でしか届かない。
        if message == WM_NOTIFY {
            // SAFETY: WM_NOTIFY の lParam は送り手の NMHDR を指す。
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize {
                if header.code == LVN_ITEMCHANGED {
                    // SAFETY: LVN_ITEMCHANGED の lParam は NMLISTVIEW を指す。
                    let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    let selection_changed = change.uChanged.contains(LVIF_STATE)
                        && ((change.uOldState ^ change.uNewState) & LVIS_SELECTED.0) != 0;
                    // 全選択（Ctrl+A）は行数ぶんの通知を一度に送ってくる。そのたびに選択を数え
                    // 直すと行数の 2 乗になるので、取り直しは投函して 1 回にまとめる。
                    if selection_changed && !self.refresh_posted {
                        self.refresh_posted = true;
                        // SAFETY: 自分の窓へ投函するだけ。
                        unsafe {
                            let _ = PostMessageW(
                                Some(window),
                                WM_REFRESH_SELECTION,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                } else if header.code == NM_DBLCLK {
                    // ここで閉じると、通知を送ってきた ListView の処理の最中に親ごと壊すことに
                    // なる。［取り消す］の押下として投函し、通知から戻った後に確定させる。
                    // SAFETY: 自分の窓へ投函するだけ。
                    unsafe {
                        let _ = PostMessageW(
                            Some(window),
                            WM_COMMAND,
                            WPARAM(ID_BTN_UNDO as usize),
                            LPARAM(0),
                        );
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

/// 履歴から表示行を組む。文言は**呼ぶたびに**現在のロケールで解決する。
///
/// [`show`] と分けてあるのは、**履歴の借用をモーダルループへ持ち込まないため**
/// （`notification_history_dialog::rows_for` と同じ理由。ループ中に完了通知が届くと、
/// 同じ `undo_stack` へ `&mut` が立つ）。
pub fn rows_for(stack: &[HistoryEntry]) -> Vec<UndoHistoryRow> {
    history_rows(
        stack,
        &UndoHistoryLabels {
            operation: &FileOperationLogic::get_operation_name,
            more: &|first, count| {
                crate::fl!(
                    "undo-history-more",
                    first = first.to_string(),
                    count = count
                )
            },
        },
    )
}

/// 取り消し履歴を開く（モーダル）。［取り消す］で閉じたら選んだ段の id を返す。
///
/// 行は開いた時点の写し（[`rows_for`]）。返した id を取り消してよいかは呼び出し側が
/// 今の履歴で判定し直す。
pub fn show(parent: HWND, rows: Vec<UndoHistoryRow>, h_font: HFONT) -> Option<Vec<u64>> {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        h_font,
        dpi,
        selected: Vec::new(),
        refresh_posted: false,
        result: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerUndoHistoryDialog"),
        title: &crate::fl!("undo-history-title"),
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
            log::error!("取り消し履歴の一覧を作成できませんでした: {e}");
            // SAFETY: `register_and_create_window` が失敗した場合、所有権は移っていない。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return None;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: モーダルループを抜けた時点でウィンドウは破棄済み。ここで所有権を回収する。
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow_mut().result.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ボタンがクライアント領域からはみ出さないこと（`notification_history_dialog` の同名
    /// テストと同じ理由で、DPI ごとにスケール後の値で見る）。
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 2, dpi);
            assert_eq!(xs.len(), 2);
            assert!(xs[0] >= 0, "{dpi} DPI: ボタンが左端より外（x={}）", xs[0]);
            assert!(
                xs[0] + width <= xs[1],
                "{dpi} DPI: ボタンどうしが重なっている"
            );
            assert!(
                xs[1] + width <= client,
                "{dpi} DPI: ボタンがクライアント右端 {client} を {} はみ出している",
                xs[1] + width - client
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

    /// 縦に積む要素が重ならず、ボタン帯までクライアント内に収まること。
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(SUMMARY_Y, dpi));
            assert!(s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi));
            assert!(s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi));
            assert!(s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi));
        }
    }
}
