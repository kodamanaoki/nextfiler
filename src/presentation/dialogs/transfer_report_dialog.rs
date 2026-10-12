//! 転送で運ばれなかった項目の一覧（#1904）。
//!
//! コピー / 移動が終わったとき、スキップ・失敗した項目が 1 件でもあれば出す。選んだ行は
//! そのまま再試行へ渡す（投入は [`TransferReportController`] の仕事で、ここは**選ばれた
//! 出所を返すだけ**——ダイアログがジョブを投入すると、モーダルループの中から進捗ダイアログ
//! を開くことになる）。
//!
//! **一覧は「名前 / 出所 / 理由」。** 出所に親フォルダーを出すのは、載るのがトップレベルとは
//! 限らないから——`box` を運んで `box\a\readme.txt` と `box\b\readme.txt` が失敗したとき、
//! 名前だけでは同じ行が 2 つ並ぶ。
//!
//! 行の組み立ては [`report_rows`](crate::presentation::windows::window_state::transfer_report_controller::report_rows)
//! という純粋関数へ落としてある（`sync_preview_dialog` / `file_verify_dialog` と同じ形）。
//! Win32 のコントロールを作らずに並びと文言をユニットテストで押さえられる。
//!
//! [`TransferReportController`]:
//!     crate::presentation::windows::window_state::TransferReportController

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVIS_STATEIMAGEMASK, LVITEMW, LVM_GETITEMSTATE, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::file_system::{FailureDetail, UnfinishedItem};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::window_state::transfer_report_controller::{
    ReportLabels, ReportRow, has_verify_rows, report_rows,
};

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
/// 再試行。**`id::ID_OK` を使わない**のは意図的で、`IsDialogMessageW` が VK_RETURN を
/// IDOK へ落としても誰も受けない＝**Enter で転送が始まらない**。一覧は行にチェックを
/// 付けてから押すものなので、Enter の一撃でファイル操作が走るほうが事故に近い
/// （`sync_preview_dialog` が主ボタンに `ID_OK` を割り当てているのとは、押した先の
/// 取り返しの付きにくさが違う）。閉じるのは Esc（`ID_CANCEL`）で効く。
const ID_RETRY: i32 = 102;

// レイアウト（96 DPI 基準）。幅は `file_verify_dialog` に揃える——**広げて解決しない**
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
/// ボタンの幅。**位置を決める [`DialogHelper::calc_right_aligned_buttons`] と同じ値でなければ
/// ならない**ので、そちらの [`BUTTON_WIDTH`] をそのまま使う。
///
/// 独自の値（110）を置いていたら、144 DPI の実機で**右のボタンがクライアント領域を 3px はみ出し、
/// 2 つのボタンが 3px 重なった**（実測。文字は切れないので目視では気付きにくい）。位置は
/// ヘルパーの 96 を前提に計算され、描画だけが 110 で行われるため——**幅を 2 か所に持った時点で
/// 破綻が確定する**。兄弟のダイアログ（`file_verify` / `sync_preview` / `connections`）は
/// いずれも 96 で、外れていたのはここだけだった。
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「名前 / 出所 / 理由」の初期幅。出所がいちばん長くなるので広く取る。
const COL_WIDTHS: [i32; 3] = [200, 340, 200];

struct DialogState {
    rows: Vec<ReportRow>,
    /// 再試行に選ばれた出所。モーダルを抜けるときに書き込む。
    selected: Rc<RefCell<Vec<PathBuf>>>,
    h_font: HFONT,
    dpi: u32,
    /// 一覧に検証の行（#1387）があるか。要約の文言を切り替える。
    has_verify: bool,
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
        // チェックボックスで選ぶ（`LVS_EX_CHECKBOXES`）。**選択（ハイライト）で代用しない**
        // ——一覧は数十行になりうるので、スクロールして拾い直すたびに前の選択が外れる形だと
        // 選び切れない。単一選択にもしない（再試行したい項目は普通ひとかたまりで複数ある）。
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
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_CHECKBOXES) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("transfer-report-col-name"),
                    crate::fl!("transfer-report-col-location"),
                    crate::fl!("transfer-report-col-reason"),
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
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_RETRY, crate::fl!("transfer-report-retry")),
            (id::ID_CANCEL, crate::fl!("common-close")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(btn_xs[index], btn_y, s(BUTTON_W, dpi), s(BUTTON_H, dpi))
                .id(*ctrl_id);
            // 帯の 2 個目以降は矢印キーで隣へ移れるよう同じ群に置く。
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_RETRY, id::ID_CANCEL],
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
                // 理由は「種別」＋詳細（あれば）。詳細を別の列にしないのは、失敗した行にしか
                // 入らない列が 1 本増えるとスキップだけの一覧が空欄だらけになるため。
                let reason = if item.detail.is_empty() {
                    item.reason.clone()
                } else {
                    format!("{}: {}", item.reason, item.detail)
                };
                for (col_index, text) in [&item.name, &item.location, &reason].iter().enumerate() {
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

    /// チェックの付いた行の出所を集める。
    ///
    /// **チェック状態は `LVM_GETITEMSTATE` の `LVIS_STATEIMAGEMASK` で読む。** 状態イメージの
    /// 添字が 2 のときチェック済み（1 が未チェック）——`LVIS_SELECTED` とは別物で、そちらを
    /// 読むと「ハイライトされている行」を返してしまう。
    fn checked_sources(&self, window: HWND) -> Vec<PathBuf> {
        // SAFETY: `window` の子の ListView へ状態を問い合わせる。
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return Vec::new();
            };
            self.rows
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    let state = SendMessageW(
                        lv,
                        LVM_GETITEMSTATE,
                        Some(WPARAM(*index)),
                        Some(LPARAM(LVIS_STATEIMAGEMASK.0 as isize)),
                    );
                    (state.0 as u32) >> 12 == 2
                })
                .map(|(_, row)| row.src.clone())
                .collect()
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
        let summary = if self.has_verify {
            crate::fl!("transfer-report-summary-verify", count = self.rows.len())
        } else {
            crate::fl!("transfer-report-summary", count = self.rows.len())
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
        match ctrl_id {
            ID_RETRY => {
                *self.selected.borrow_mut() = self.checked_sources(window);
                DialogHelper::restore_parent_and_close(window);
            }
            // 閉じるときは何も選ばれていない扱い。**ここで `selected` を消さない**——
            // 既定は空のままなので、書かないことがそのまま「再試行しない」になる。
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// 一覧を出し、**再試行に選ばれた出所**を返す（何も選ばれなければ空）。
///
/// 投入はここでは行わない（モジュールの冒頭を参照）。`is_move` は文言の出し分けだけに使う
/// ——コピーと移動では「運ばれなかった」の意味が違う（移動なら出所に残っている）。
pub fn show(
    parent: HWND,
    unfinished: &[UnfinishedItem],
    is_move: bool,
    h_font: HFONT,
) -> Vec<PathBuf> {
    // SAFETY: `parent` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    // 理由の詳細は**表示のたびに**現在のロケールで解決する（#1652）。`AppError` の
    // `Display` は英語固定の開発者向け文字列なので、そこを通すと ja でも英語が出る。
    let rows = report_rows(
        unfinished,
        &ReportLabels {
            skipped: &crate::fl!("transfer-report-reason-skipped"),
            failed: &crate::fl!("transfer-report-reason-failed"),
            unknown: &crate::fl!("transfer-report-reason-unknown"),
            mismatch: &crate::fl!("transfer-report-reason-verify-mismatch"),
            unreadable: &crate::fl!("transfer-report-reason-verify-unreadable"),
            not_verified: &crate::fl!("transfer-report-reason-not-verified"),
        },
        &|detail| match detail {
            FailureDetail::Raw(text) => text.clone(),
            FailureDetail::Localized { key, args } => ErrorPresenter::localize_parts(key, args),
        },
    );
    let has_verify = has_verify_rows(unfinished);
    let selected: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::new(RefCell::new(DialogState {
        rows,
        selected: selected.clone(),
        h_font,
        dpi,
        has_verify,
    }));
    let state_ptr = Rc::into_raw(state.clone());

    // 検証の行（運べたが一致しない等）には「コピーされなかった」が合わない（#1387）。
    let title = if has_verify {
        crate::fl!("transfer-report-title-copy-verify")
    } else if is_move {
        crate::fl!("transfer-report-title-move")
    } else {
        crate::fl!("transfer-report-title-copy")
    };
    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerTransferReportDialog"),
        title: &title,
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
            log::error!("転送結果の一覧を作成できませんでした: {e}");
            // SAFETY: `register_and_create_window` が失敗した場合、所有権は移っていない。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return Vec::new();
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: モーダルループを抜けた時点でウィンドウは破棄済み。ここで所有権を回収する。
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
    selected.borrow().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **ボタンの帯がクライアント領域からはみ出さず、隣と重ならないこと。**
    ///
    /// 位置は [`DialogHelper::calc_right_aligned_buttons`] が決め、描画の幅は [`BUTTON_W`] が
    /// 決める——**幅を 2 か所に持つと、値がずれた瞬間に静かに壊れる**。実際 110 を独自に
    /// 置いていたときは、144 DPI の実機で右のボタンがクライアント右端を 3px 超え、2 つが 3px
    /// 重なっていた。文字は切れないので、**文言の長さを測るテストでは捕まらない**。
    ///
    /// DPI を複数見るのは、スケール後の丸めで初めて出る差を拾うため（この不具合は 144 DPI の
    /// 実機で見つかった）。
    #[test]
    fn the_button_row_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 2, dpi);
            assert_eq!(xs.len(), 2);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: 左のボタンがクライアント左端より外に出ている（x={}）",
                xs[0]
            );
            assert!(
                xs[0] + width <= xs[1],
                "{dpi} DPI: ボタンが重なっている（左 {}..{}、右 {}）",
                xs[0],
                xs[0] + width,
                xs[1]
            );
            assert!(
                xs[1] + width <= client,
                "{dpi} DPI: 右のボタンがクライアント右端 {client} を {} はみ出している",
                xs[1] + width - client
            );
        }
    }
}
