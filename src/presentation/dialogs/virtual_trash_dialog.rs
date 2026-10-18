//! 仮想ごみ箱の復元画面（#2714、移動メニュー「仮想ごみ箱を開く」／コマンドパレット
//! `open-virtual-trash`）。
//!
//! 仮想ごみ箱（#1434）の退避は `Z` で戻せるが、取り消し履歴は再起動で消える。ここは退避フォルダーの
//! `manifest.toml` を読み、退避した項目を「削除日時 / 名前 / 元の場所 / 状態」で新しい順に並べて、
//! ［元に戻す］［完全に削除］［すべて空にする］の入口になる。
//!
//! 画面は**選んだ行と押したボタンを返すだけ**で、ファイルにもジョブにも触れない（取り消し履歴
//! #1463 と同じ作り）。恒久削除の確認も閉じた後に呼び出し側が出す——この窓の状態を借りたまま
//! 確認のモーダルループを回すと、ループ中に届いた通知がこの窓の状態を借り直す。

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

use crate::presentation::components::virtual_trash::{RowStatus, VirtualTrashRow};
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
const ID_BTN_RESTORE: i32 = 102;
const ID_BTN_DISCARD: i32 = 103;
const ID_BTN_EMPTY: i32 = 104;
const ID_BTN_OPEN_FOLDER: i32 = 105;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// 選択の取り直し（投函してまとめる。`undo_history_dialog` と同じ）。
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// レイアウト（96 DPI 基準）。幅は `undo_history_dialog` に揃える。
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
/// 右寄せの帯に並ぶボタンの数（元に戻す・完全に削除・すべて空にする・閉じる）。
const RIGHT_BUTTONS: i32 = 4;
/// 左端の［フォルダーを開く］。文言が長いので右の帯より広くする。
const OPEN_FOLDER_W: i32 = 130;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「削除日時 / 名前 / 元の場所 / 状態」の初期幅。合計を [`CONTENT_W`] より少し小さくして
/// あるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 4] = [130, 190, 280, 120];

/// 押されたボタン。行は表示した `rows` の添字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualTrashChoice {
    /// 選んだ行を元の場所へ戻す（選択はすべて戻せる行）。
    Restore(Vec<usize>),
    /// 選んだ行を完全に削除する（確認は呼び出し側）。
    Discard(Vec<usize>),
    /// 開いたときに見えていた退避をすべて完全に削除する（確認は呼び出し側）。
    EmptyAll,
    /// 退避フォルダーを一覧で開く（手で中身を見る・運ぶ）。
    OpenFolder,
}

struct DialogState {
    rows: Vec<VirtualTrashRow>,
    /// 退避単位が 1 つでもあるか（行の無い、manifest だけの単位も含む）。［すべて空にする］の可否。
    has_entries: bool,
    h_font: HFONT,
    dpi: u32,
    selected: Vec<usize>,
    refresh_posted: bool,
    result: Option<VirtualTrashChoice>,
}

/// 選択の判定。要約行とボタンの有効状態はここから決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    NoneSelected,
    /// すべて戻せる。`partial` は「一部のみ削除」の行を含むか。
    Restorable {
        count: usize,
        partial: bool,
    },
    /// 戻せない行を含む（完全に削除はできる）。
    HasUnrestorable {
        unrestorable: usize,
    },
}

fn verdict(rows: &[VirtualTrashRow], selected: &[usize]) -> Verdict {
    if selected.is_empty() {
        return Verdict::NoneSelected;
    }
    let statuses = selected
        .iter()
        .filter_map(|&r| rows.get(r))
        .map(|r| r.status);
    let unrestorable = statuses.clone().filter(|s| !s.is_restorable()).count();
    if unrestorable > 0 {
        return Verdict::HasUnrestorable { unrestorable };
    }
    Verdict::Restorable {
        count: selected.len(),
        partial: statuses.clone().any(|s| s == RowStatus::Partial),
    }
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
        // 複数選択（`LVS_SINGLESEL` を付けない）。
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
                    crate::fl!("virtual-trash-col-time"),
                    crate::fl!("virtual-trash-col-name"),
                    crate::fl!("virtual-trash-col-location"),
                    crate::fl!("virtual-trash-col-status"),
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

        // 左端の［フォルダーを開く］。退避フォルダーが無くても押せる（呼び出し側がトーストで伝える）。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("virtual-trash-button-open-folder"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect(MARGIN_H, BUTTON_Y, OPEN_FOLDER_W, BUTTON_H)
            .id(ID_BTN_OPEN_FOLDER)
            .build()?;

        // 右の帯。［元に戻す］［完全に削除］は選ぶまで無効、［すべて空にする］は退避が無ければ無効。
        // 既定ボタンは［閉じる］——何も選んでいないときの Enter は何もしない（戻せる選択での
        // Enter は `ID_OK` の腕で戻す）。
        let btn_xs = DialogHelper::calc_right_aligned_buttons(
            s(DIALOG_CLIENT_WIDTH, dpi),
            RIGHT_BUTTONS,
            dpi,
        );
        let right = [
            (
                ID_BTN_RESTORE,
                crate::fl!("virtual-trash-button-restore"),
                true,
            ),
            (
                ID_BTN_DISCARD,
                crate::fl!("virtual-trash-button-discard"),
                true,
            ),
            (
                ID_BTN_EMPTY,
                crate::fl!("virtual-trash-button-empty"),
                !self.has_entries,
            ),
        ];
        for (i, (ctrl_id, text, disabled)) in right.into_iter().enumerate() {
            let mut style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32);
            if disabled {
                style |= WS_DISABLED;
            }
            let mut builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    btn_xs[i],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_W, dpi),
                    s(BUTTON_H, dpi),
                )
                .id(ctrl_id);
            if i > 0 {
                // 帯のボタンは矢印キーで隣へ移れるよう同じ群に置く（#1697）。
                builder = builder.group_member(GroupMember::Button);
            }
            builder.build()?;
        }
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[3],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_BTN_OPEN_FOLDER,
                ID_BTN_RESTORE,
                ID_BTN_DISCARD,
                ID_BTN_EMPTY,
                ID_BTN_CLOSE,
            ],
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
                let cells = [&item.time, &item.name, &item.location, &status];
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

    /// ListView の選択を取り直し、要約行とボタンの有効状態へ映す。
    fn refresh_selection(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        let verdict = verdict(&self.rows, &self.selected);
        let summary = if self.rows.is_empty() {
            crate::fl!("virtual-trash-empty")
        } else {
            summary_text(verdict)
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。子窓は `window` が作ったもの。
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_RESTORE) {
                let _ = EnableWindow(btn, matches!(verdict, Verdict::Restorable { .. }));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_DISCARD) {
                let _ = EnableWindow(btn, verdict != Verdict::NoneSelected);
            }
        }
    }

    /// 押されたボタンを控えて閉じる。押せない状態なら何もしない（ボタンは無効でも、Enter と
    /// ダブルクリックはボタンを通らずに［元に戻す］としてここへ来る）。
    fn choose(&mut self, window: HWND, ctrl_id: i32) {
        self.selected = selected_rows(window);
        let verdict = verdict(&self.rows, &self.selected);
        let choice = match ctrl_id {
            ID_BTN_RESTORE if matches!(verdict, Verdict::Restorable { .. }) => {
                VirtualTrashChoice::Restore(self.selected.clone())
            }
            ID_BTN_DISCARD if verdict != Verdict::NoneSelected => {
                VirtualTrashChoice::Discard(self.selected.clone())
            }
            ID_BTN_EMPTY if self.has_entries => VirtualTrashChoice::EmptyAll,
            ID_BTN_OPEN_FOLDER => VirtualTrashChoice::OpenFolder,
            _ => return,
        };
        self.result = Some(choice);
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
        RowStatus::Ready => crate::fl!("virtual-trash-status-ready"),
        RowStatus::Partial => crate::fl!("virtual-trash-status-partial"),
        RowStatus::Unresolvable => crate::fl!("virtual-trash-status-unresolvable"),
        RowStatus::Unreadable => crate::fl!("virtual-trash-status-unreadable"),
    }
}

fn summary_text(verdict: Verdict) -> String {
    match verdict {
        Verdict::NoneSelected => crate::fl!("virtual-trash-summary-none"),
        Verdict::Restorable {
            count,
            partial: false,
        } => crate::fl!("virtual-trash-summary-ready", count = count),
        Verdict::Restorable {
            count,
            partial: true,
        } => crate::fl!("virtual-trash-summary-partial", count = count),
        Verdict::HasUnrestorable { unrestorable } => {
            crate::fl!("virtual-trash-summary-unrestorable", count = unrestorable)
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
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // Enter は既定ボタンを引けずに `IDOK` で届く（`undo_history_dialog` と同じ）。
            // 一覧で選んで Enter を押したなら戻す意図なので、戻せる選択のときだけ確定する。
            id::ID_OK => self.choose(window, ID_BTN_RESTORE),
            ID_BTN_RESTORE | ID_BTN_DISCARD | ID_BTN_EMPTY | ID_BTN_OPEN_FOLDER => {
                self.choose(window, ctrl_id)
            }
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
                    // 全選択（Ctrl+A）は行数ぶんの通知を一度に送ってくるので、取り直しは投函して
                    // 1 回にまとめる。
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
                    // 通知を送ってきた ListView の処理の最中に親ごと壊さないよう、［元に戻す］の
                    // 押下として投函し、通知から戻った後に確定させる。
                    // SAFETY: 自分の窓へ投函するだけ。
                    unsafe {
                        let _ = PostMessageW(
                            Some(window),
                            WM_COMMAND,
                            WPARAM(ID_BTN_RESTORE as usize),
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

/// 仮想ごみ箱の復元画面を開く（モーダル）。ボタンで閉じたらその選択を返す。
///
/// 行は開いた時点の写し（[`trash_rows`](crate::presentation::components::virtual_trash::trash_rows)）。
/// 返した添字を何に写すかは呼び出し側が同じ写しで決める。
pub fn show(
    parent: HWND,
    rows: Vec<VirtualTrashRow>,
    has_entries: bool,
    h_font: HFONT,
) -> Option<VirtualTrashChoice> {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        has_entries,
        h_font,
        dpi,
        selected: Vec::new(),
        refresh_posted: false,
        result: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerVirtualTrashDialog"),
        title: &crate::fl!("virtual-trash-title"),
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
            log::error!("仮想ごみ箱の画面を作成できませんでした: {e}");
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

    fn row(status: RowStatus) -> VirtualTrashRow {
        VirtualTrashRow {
            entry: 0,
            item: Some(0),
            time: String::new(),
            name: String::new(),
            location: String::new(),
            status,
        }
    }

    /// 戻せない行が 1 つでも混ざれば［元に戻す］は押せない。部分削除の行は戻せるが、要約で
    /// 結合になることを伝える。取り違えると落ちる。
    #[test]
    fn verdict_blocks_restore_on_any_unrestorable_row() {
        let rows = vec![
            row(RowStatus::Ready),
            row(RowStatus::Partial),
            row(RowStatus::Unresolvable),
            row(RowStatus::Unreadable),
        ];
        assert_eq!(verdict(&rows, &[]), Verdict::NoneSelected);
        assert_eq!(
            verdict(&rows, &[0]),
            Verdict::Restorable {
                count: 1,
                partial: false
            }
        );
        assert_eq!(
            verdict(&rows, &[0, 1]),
            Verdict::Restorable {
                count: 2,
                partial: true
            }
        );
        assert_eq!(
            verdict(&rows, &[0, 2, 3]),
            Verdict::HasUnrestorable { unrestorable: 2 }
        );
    }

    /// 左の［フォルダーを開く］と右の帯がクライアント内に収まり、重ならないこと（DPI ごと）。
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, RIGHT_BUTTONS, dpi);
            assert_eq!(xs.len(), RIGHT_BUTTONS as usize);
            assert!(
                s(MARGIN_H, dpi) + s(OPEN_FOLDER_W, dpi) < xs[0],
                "{dpi} DPI: ［フォルダーを開く］が右の帯に重なる"
            );
            for pair in xs.windows(2) {
                assert!(
                    pair[0] + width <= pair[1],
                    "{dpi} DPI: ボタンどうしが重なっている"
                );
            }
            assert!(
                xs[xs.len() - 1] + width <= client,
                "{dpi} DPI: ボタンがクライアント右端をはみ出している"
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
