//! ジョブ一覧（#2019、メニューバー「ツール > ジョブ一覧」／コマンドパレット）。
//!
//! Exclusive レーンは全ファイル操作を直列実行する（#445）ので、待ち行列は必ずできる。
//! ところが順番待ちのジョブは進捗ダイアログにも出ず、**UI から一切見えなかった**。ここは
//! 実行中・待機中のジョブを「種別 / 対象 / 投入時刻 / 状態」で投入順に出し、選んだ 1 件を
//! 中止できるようにする画面である。行の組み立ては
//! [`job_list`](crate::presentation::components::job_list) の純関数が持つ。
//!
//! # モードレスでなければならない
//!
//! **[`DialogHelper::run_modal_loop`] を通してはいけない。** 一覧は開いている間じゅう
//! ジョブの状態を反映し続ける＝`AppMessage` を処理し続けるということで、モーダルループの
//! 中で `wnd_proc` へ再入する。これは #1940 / #1942 / #1957 が閉じた
//! 「モーダルループを跨ぐ `&mut WindowState`」の族そのもので、`dispatch_commands!` が渡す
//! `&mut WindowState` が生きたまま、再入した `wnd_proc` が `GWLP_USERDATA` から別の `&mut`
//! を作る。**行を所有値へ写しても外側の可変参照は生きたまま**なので、写しでは閉じない。
//!
//! 通知履歴（#1411）がモーダルで成立しているのは、あちらが開いた時点のスナップショットを
//! 見せるだけでライブ更新が要らないからで、ここを同じ形にすると成立しない。踏襲するのは
//! **進捗ダイアログ**（`WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER`、`is_modal()` が偽）
//! のほう。
//!
//! # 更新の駆動はタイマー 1 本
//!
//! `Queued → Running` の遷移は**ワーカースレッドで起き、UI へ通知されない**
//! （`JobManager::run_job` の `set_status`）。投入と完了にフックを足しても、この遷移だけは
//! 拾えずタイマーが要る——だから駆動を 2 本に増やさず、[`REFRESH_INTERVAL_MS`] のタイマー
//! だけにしてある。窓が受けた `WM_TIMER` は [`AppMessage::RefreshJobList`] として主窓へ
//! 投函され、主窓の側が `JobManager` と `pending_op_labels` から行を組んで
//! [`set_rows`] で押し込む（一覧が `WindowState` を直に覗かない）。
//!
//! # 開いている窓は 1 つ、その持ち主はこのモジュール
//!
//! 開いている窓の `HWND` は [`ACTIVE`] が唯一の持ち主で、`WM_CREATE` で入り `WM_DESTROY`
//! で消える。`WindowState` に持たせないのは、**寿命を知っているのが窓自身だけ**だから
//! ——`WindowState` 側へ写しを置くと、閉じたことを伝える通知が要り、その通知を取りこぼした
//! 瞬間に「開いていることになっている閉じた窓」ができる。
//!
//! [`DialogHelper::run_modal_loop`]: crate::presentation::dialogs::dialog_helper::DialogHelper::run_modal_loop
//! [`AppMessage::RefreshJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::RefreshJobList

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_GETSELECTEDCOUNT,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, IsChild, IsDialogMessageW, IsWindow, KillTimer, MSG,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NOTIFY, WM_TIMER, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::job_manager::JobId;
use crate::presentation::components::job_list::JobRow;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// `SS_PATHELLIPSIS`。長い文言を途中で省略して末尾を残す STATIC スタイル。
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

/// `LVNI_SELECTED`（`LVM_GETNEXTITEM` に渡す「選択されている次の項目」の指定）。
const LVNI_SELECTED: isize = 0x0002;

/// 一覧を組み直す間隔（ミリ秒）。
///
/// `Queued → Running` の遷移に通知が無いのでポーリングするしかない（モジュールコメント）。
/// 中身が変わっていなければ [`DialogState::apply_rows`] が ListView を一切触らないので、
/// 何も起きていない間の負荷は「行を組んで等値比較する」だけになる。
const REFRESH_INTERVAL_MS: u32 = 400;

/// 更新タイマーの id。**この窓自身の名前空間**で、主窓の
/// [`timer`](crate::presentation::constants::timer) とは別物（宛先 `HWND` が違う）。
const REFRESH_TIMER_ID: usize = 1;

/// 主窓が組み直した行を押し込むための私信。
///
/// **この窓（クラス `NextFilerJobListWindow`）にしか送らない。** `LPARAM` は
/// `Box::into_raw(Box<Vec<JobRow>>)` の生ポインタで、受け取った側が所有権をちょうど 1 回
/// 回収する（`WM_APP_DISPATCH` と同じ搬送規約）。主窓の `WM_APP_DISPATCH` は `WM_APP + 0`
/// だが、あちらは主窓へしか届かないので値が近くても混ざらない。
const WM_JOB_LIST_SET_ROWS: u32 = WM_APP + 1;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_BTN_CANCEL_JOB: i32 = 102;
/// 閉じるボタン。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける
/// （`notification_history_dialog` と同じ扱い）。
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// レイアウト（96 DPI 基準）。幅は `notification_history_dialog` / `transfer_report_dialog` に
// 揃える——**広げて解決しない**（#643 が 880 まで広げて 150% の実機で画面外へはみ出した）。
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
/// [`BUTTON_WIDTH`]: crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// 「種別 / 対象 / 投入時刻 / 状態」の初期幅。
///
/// 投入時刻は `HH:MM:SS` 固定長、状態は 1 語、種別も短い語なので、余りはすべて対象へ回す
/// ——「report.txt ほか 3 件 → D:\backup」がいちばん長い。合計を [`CONTENT_W`] より小さく
/// してあるのは縦スクロールバーのぶん。
const COL_WIDTHS: [i32; 4] = [130, 380, 90, 100];

/// フォントを配る先と、DPI が変わったときに置き直す先。**同じ集合でなければならない**ので
/// 定数 1 つに持つ（片方にだけ足すと、その部品だけ古い DPI のまま取り残される）。
const ALL_CONTROL_IDS: [i32; 4] = [ID_LISTVIEW, ID_SUMMARY, ID_BTN_CANCEL_JOB, ID_BTN_CLOSE];

/// 各コントロールの置き場所を、その DPI のピクセルで求める。
///
/// **作成時も DPI 変更時もここから引く。** 2 か所へ座標を書くと、DPI をまたいだときだけ
/// 位置が食い違う——開いたまま別の DPI のモニターへ動かす窓（この一覧はモードレスなので
/// 開きっぱなしになる）でしか出ないので、目視でも気づきにくい。
fn control_layout(dpi: u32) -> [(i32, i32, i32, i32, i32); ALL_CONTROL_IDS.len()] {
    let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
    [
        (
            ID_LISTVIEW,
            s(MARGIN_H, dpi),
            s(LIST_Y, dpi),
            s(CONTENT_W, dpi),
            s(LIST_H, dpi),
        ),
        (
            ID_SUMMARY,
            s(MARGIN_H, dpi),
            s(SUMMARY_Y, dpi),
            s(CONTENT_W, dpi),
            s(ROW_H, dpi),
        ),
        (
            ID_BTN_CANCEL_JOB,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            s(BUTTON_W, dpi),
            s(BUTTON_H, dpi),
        ),
        (
            ID_BTN_CLOSE,
            btn_xs[1],
            s(BUTTON_Y, dpi),
            s(BUTTON_W, dpi),
            s(BUTTON_H, dpi),
        ),
    ]
}

thread_local! {
    /// 開いているジョブ一覧の `HWND`（無ければ null）。
    ///
    /// UI スレッド専用。窓が `WM_CREATE` で入れ、`WM_DESTROY` で消す——**寿命を知っている
    /// のは窓自身だけ**なので、持ち主をここ 1 か所にする。
    static ACTIVE: Cell<isize> = const { Cell::new(0) };
}

/// 開いているジョブ一覧があればその `HWND`。
pub fn active() -> Option<HWND> {
    let raw = ACTIVE.with(|a| a.get());
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut _);
    // SAFETY: `hwnd` は本モジュールが作った窓。破棄済みなら `WM_DESTROY` で 0 に戻して
    // あるが、念のため OS 側にも確かめる。
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        Some(hwnd)
    } else {
        None
    }
}

/// メッセージループの前処理（`MainWindow::run` から呼ぶ）。
///
/// **モードレスの窓はダイアログのキー操作を自分では受け取れない。** `Tab` の巡回も `Esc` の
/// 取り消しも `IsDialogMessageW` が作る動きで、主窓のループはそれを呼んでいない
/// （進捗ダイアログで `Tab` も `Esc` も効かないのはこのため）。ここで一覧宛てのメッセージ
/// だけを通す。
///
/// 宛先を**この窓とその子に限る**のが肝で、限らないと一覧が開いている間じゅう主窓や一覧
/// ビューのキー入力まで `IsDialogMessageW` が食う。戻り値が真なら呼び出し側は
/// `TranslateMessage` / `DispatchMessageW` を飛ばす。
pub fn pretranslate(message: &MSG) -> bool {
    let Some(window) = active() else {
        return false;
    };
    let target = message.hwnd;
    // SAFETY: どちらも有効なウィンドウハンドル。
    let mine = target == window || unsafe { IsChild(window, target) }.as_bool();
    if !mine {
        return false;
    }
    // SAFETY: `window` は生存を確かめた自前の窓。
    unsafe { IsDialogMessageW(window, message) }.as_bool()
}

/// 組み直した行を一覧へ押し込む。開いていなければ何もしない。
///
/// 中身が前回と同じなら受け取り側が ListView を一切触らないので、呼ぶ側は差分を考えなくてよい。
pub fn set_rows(window: HWND, rows: Vec<JobRow>) {
    let boxed = Box::into_raw(Box::new(rows));
    // SAFETY: `window` は自前の窓。`boxed` の所有権は受け取り側が回収する。
    let consumed = unsafe {
        SendMessageW(
            window,
            WM_JOB_LIST_SET_ROWS,
            Some(WPARAM(0)),
            Some(LPARAM(boxed as isize)),
        )
    }
    .0 != 0;
    if !consumed {
        // 受け取り側まで届かなかった（窓が消えた・状態が借用中）。ここで捨てないと漏れる。
        // SAFETY: 誰も回収していないポインタを 1 回だけ戻す。
        unsafe {
            drop(Box::from_raw(boxed));
        }
    }
}

struct DialogState {
    /// いま ListView に並んでいる行。**選択の復元はこの `id` で行う**（行番号ではない）。
    rows: Vec<JobRow>,
    /// `AppMessage` の投函先（主ウィンドウ）。
    owner: HWND,
    h_font: HFONT,
    /// DPI が変わったときに作り直すフォント。作成時は呼び出し側の UI フォント（[`h_font`]）を
    /// 使い、初めて DPI が変わったところで自前のものへ差し替える（進捗ダイアログと同じ形）。
    ///
    /// [`h_font`]: Self::h_font
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let layout = control_layout(dpi);
        // SAFETY: コモンコントロールの初期化。多重呼び出しは無害。
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // 単一選択（`LVS_SINGLESEL`）にする。中止の対象はちょうど 1 件で、複数選べると
        // 「どれが中止されるのか」が押すまで分からない。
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
            .rect_raw(layout[0].1, layout[0].2, layout[0].3, layout[0].4)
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
                    crate::fl!("job-list-col-operation"),
                    crate::fl!("job-list-col-target"),
                    crate::fl!("job-list-col-submitted"),
                    crate::fl!("job-list-col-status"),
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
            .rect_raw(layout[1].1, layout[1].2, layout[1].3, layout[1].4)
            .id(ID_SUMMARY)
            .build()?;

        // 右詰めで「中止」「閉じる」の順。既定ボタンは閉じる側に置く——`Enter` が誤って
        // ジョブを止める側へ落ちないようにするため。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("job-list-cancel-selected"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[2].1, layout[2].2, layout[2].3, layout[2].4)
            .id(ID_BTN_CANCEL_JOB)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            // 同じ帯の 2 個目。矢印キーで隣のボタンへ移れるよう群を続ける（#1697）。
            .group_member(GroupMember::Button)
            .rect_raw(layout[3].1, layout[3].2, layout[3].3, layout[3].4)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// いま選ばれている行の番号。選択が無ければ `None`。
    fn selected_row(window: HWND) -> Option<usize> {
        // SAFETY: `window` の子として作った ListView へ問い合わせる。
        unsafe {
            let lv = GetDlgItem(Some(window), ID_LISTVIEW).ok()?;
            if SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 == 0 {
                return None;
            }
            let index = SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED)),
            )
            .0;
            if index < 0 {
                None
            } else {
                Some(index as usize)
            }
        }
    }

    /// いま選ばれているジョブ。
    ///
    /// **行番号ではなく `JobId` を持ち回る**（#1593 の教訓）。並びは更新のたびに変わるので、
    /// 番号のまま押すと別のジョブを止めうる。
    fn selected_job(&self, window: HWND) -> Option<JobId> {
        self.rows.get(Self::selected_row(window)?).map(|row| row.id)
    }

    fn select_row(window: HWND, row: usize) {
        // SAFETY: `window` の子として作った ListView へ選択状態を書く。
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            let mut item = LVITEMW {
                stateMask: flags,
                state: flags,
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            SendMessageW(lv, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        }
    }

    /// 中止ボタンは選択があるときだけ押せる。
    ///
    /// 常に押せる形にすると「押しても何も起きないボタン」ができる（#1183 と同じ壊れ方）。
    fn update_button_states(window: HWND) {
        let enabled = Self::selected_row(window).is_some();
        // SAFETY: `window` の子として作ったボタン。
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_CANCEL_JOB) {
                let _ = EnableWindow(btn, enabled);
            }
        }
    }

    fn fill_list(&self, window: HWND) {
        // SAFETY: `window` の子として作った ListView へ行を挿す。
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, item) in self.rows.iter().enumerate() {
                for (col_index, text) in
                    [&item.operation, &item.target, &item.submitted, &item.status]
                        .iter()
                        .enumerate()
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

    fn update_summary(&self, window: HWND) {
        // 0 件は「まだ何も無い」と「壊れて出せていない」の区別が付かないので、件数ではなく
        // 専用の文言を出す（`notification_history_dialog` と同じ判断）。
        let summary = if self.rows.is_empty() {
            crate::fl!("job-list-empty")
        } else {
            crate::fl!("job-list-summary", count = self.rows.len())
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` は null 終端。呼び出しの間だけ渡す。
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
        }
    }

    /// 新しい行を反映する。
    ///
    /// **中身が同じなら ListView を 1 度も触らない。** [`REFRESH_INTERVAL_MS`] ごとに貼り直すと、
    /// 何も起きていない間じゅう選択が飛び、ちらつき、中止ボタンが押せなくなる。
    ///
    /// 変わっているときは選択を `JobId` で覚えて貼り直し、**同じジョブがまだ居れば**選び直す。
    /// 居なければ選択は空に戻る——消えたのは完了したか止まったジョブなので、その位置にある
    /// 別のジョブを黙って選ぶほうが危ない。
    fn apply_rows(&mut self, window: HWND, rows: Vec<JobRow>) {
        if self.rows == rows {
            return;
        }
        let keep = self.selected_job(window);
        self.rows = rows;
        self.fill_list(window);
        if let Some(id) = keep
            && let Some(index) = self.rows.iter().position(|row| row.id == id)
        {
            Self::select_row(window, index);
        }
        self.update_summary(window);
        Self::update_button_states(window);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        self.update_summary(window);
        Self::update_button_states(window);
        ACTIVE.with(|a| a.set(window.0 as isize));
        // SAFETY: 自分自身へタイマーを張る。`WM_DESTROY` で必ず落とす。
        unsafe {
            let _ = SetTimer(Some(window), REFRESH_TIMER_ID, REFRESH_INTERVAL_MS, None);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_BTN_CANCEL_JOB => {
                // 中止の機構は既にある（`submit()` が投入時点でトークンを登録し、`run_job` は
                // `execute()` の前に見る）。ここは **`JobId` を名指しするだけ**で、進捗
                // ダイアログの中止ボタンとまったく同じ合流点（`handle_file_op_cancel`）へ落とす。
                if let Some(job_id) = self.selected_job(window) {
                    post_app_message(self.owner, AppMessage::FileOpCancel { job_id });
                }
            }
            // `Esc` は `IDCANCEL`、`Enter` は `IDOK` で届きうる（`notification_history_dialog`
            // の [`ID_BTN_CLOSE`] の doc 参照）。どちらも閉じる。
            ID_BTN_CLOSE | id::ID_OK => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    /// DPI が変わったら、フォントと窓と子コントロールを新しい尺で置き直す。
    ///
    /// **モードレスの窓では必須**——開いている間に別 DPI のモニターへ動かされうる
    /// （このアプリのマニフェストは `PerMonitorV2` なので `WM_DPICHANGED` は実際に届く）。
    /// 置き直さないと、窓の物理サイズ・文字の大きさ・列幅・ボタン位置が開いたときの DPI の
    /// まま固まる。踏襲元の進捗ダイアログと同じ形。
    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            self.h_font = new_font;
            if let Some(old) = self.owned_font.replace(new_font) {
                // SAFETY: 自分で作って自分だけが持っていたフォント。差し替え済みなので落とす。
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // SAFETY: 窓を OS の推奨矩形へ移し、子を新しい尺で置き直す。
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
            for (ctrl_id, x, y, w, h) in control_layout(new_dpi) {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            // 列幅は子の再配置では追従しないので別に打つ。
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                for (index, width) in COL_WIDTHS.iter().enumerate() {
                    SendMessageW(
                        lv,
                        LVM_SETCOLUMNWIDTH,
                        Some(WPARAM(index)),
                        Some(LPARAM(s(*width, new_dpi) as isize)),
                    );
                }
            }
            // **窓ぜんぶを無効化する。** ボタン帯（[`DialogHandler::button_area_top`] が塗る
            // 地と区切り線）は自前描画で、`SetWindowPos` では塗り直されない。しかも
            // `DialogHelper::register_and_create_window` のクラスは `style` を既定（0）で
            // 登録していて **`CS_HREDRAW` / `CS_VREDRAW` を持たない**ので、大きさが変わっても
            // 既に描いてある領域は無効にならない——新しく露出した部分だけが塗られ、帯が
            // **途中で切れて残る**（2026-09-10 の目視で、96 DPI へ移した一覧の帯が左端まで
            // 届かなかった）。進捗ダイアログが置き直しの最後にこれを打っているのと同じ理由。
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        // SAFETY: `on_create` で張ったタイマーを落とす。
        unsafe {
            let _ = KillTimer(Some(window), REFRESH_TIMER_ID);
        }
        if let Some(font) = self.owned_font.take() {
            // SAFETY: `on_dpi_changed` が作った自前のフォント。窓と一緒に片付ける。
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        ACTIVE.with(|a| a.set(0));
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_JOB_LIST_SET_ROWS => {
                // SAFETY: 搬送規約どおり `LPARAM` は `Box::into_raw(Box<Vec<JobRow>>)`。
                // 所有権をここでちょうど 1 回回収し、消費したことを非 0 で返す。
                let rows = unsafe { *Box::from_raw(lparam.0 as *mut Vec<JobRow>) };
                self.apply_rows(window, rows);
                Some(LRESULT(1))
            }
            WM_TIMER => {
                // 主窓へ「組み直して押し込んでくれ」と頼む。ここから `WindowState` は覗かない
                // ——覗ける形にすると、この窓が主窓の借用規約の外側へ出てしまう。
                post_app_message(self.owner, AppMessage::RefreshJobList);
                Some(LRESULT(0))
            }
            WM_NOTIFY => {
                // 選択が変われば中止ボタンの可否も変わる。`None` を返して既定の処理も通す。
                Self::update_button_states(window);
                None
            }
            _ => None,
        }
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// ジョブ一覧を開く（**モードレス**）。
///
/// 既に開いていれば新しく作らず、前面へ出して行だけ更新する——2 枚出ると、どちらで中止した
/// のか分からなくなるうえ [`ACTIVE`] の持ち主も割れる。
pub fn open(owner: HWND, rows: Vec<JobRow>, h_font: HFONT) {
    if let Some(existing) = active() {
        set_rows(existing, rows);
        // SAFETY: 生存を確かめた自前の窓。
        unsafe {
            let _ = SetForegroundWindow(existing);
        }
        return;
    }

    // SAFETY: `owner` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(owner) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        owner,
        h_font,
        owned_font: None,
        dpi,
    }));
    // 生ポインタを手放したあと、**それを回収したのが誰なのか**を安全に知るための見張り。
    // 強参照が 0 でも `Weak` は割り当てを生かしたままなので、解放済みでも数を読める。
    let ownership = Rc::downgrade(&state);
    let state_ptr = Rc::into_raw(state);

    // 非モーダルなので、`Rc` の解放は `WM_DESTROY` が `dialog_wnd_proc` の中で行う
    // （`DialogHandler::is_modal` の doc）。ここで持ち続けてはいけない。
    if let Err(e) = DialogHelper::register_and_create_window(WindowCreateParams {
        parent: owner,
        class_name: w!("NextFilerJobListWindow"),
        title: &crate::fl!("job-list-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        ex_style: WINDOW_EX_STYLE::default(),
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    }) {
        log::error!("ジョブ一覧を作成できませんでした: {e}");
        // **無条件に回収してはいけない。** 作成の失敗は 2 通りあって、所有権の行方が逆になる:
        //
        // - **`WM_CREATE` へ到達する前の失敗**（クラス登録・`CreateWindowExW` 自体の失敗）
        //   ——`dialog_wnd_proc` は 1 度も走っていないので、戻さないと `RefCell` が漏れる。
        // - **`on_create` が `-1` を返した失敗**——Win32 はこのとき窓を破棄してから
        //   `CreateWindowExW` を失敗として返す。その破棄で `WM_DESTROY` が走り、非モーダル
        //   経路が**既に `Rc::from_raw` している**（`DialogHandler::is_modal` の doc）。
        //   ここでもう一度戻すと二重解放になる。この窓は `create_controls` の失敗で実際に
        //   `-1` を返すので、これは机上の経路ではない（PR#2035 のレビュー指摘）。
        //
        // 見分けは**強参照が残っているか**で付ける。`Weak` からなら解放後でも安全に読める。
        if ownership.strong_count() > 0 {
            // SAFETY: 強参照が残っている＝この生ポインタの持ち分はまだ誰にも回収されて
            // いない。ここで 1 度だけ戻す。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(raw_id: u64, status: &str) -> JobRow {
        JobRow {
            id: JobId::from_raw(raw_id),
            operation: "コピー".to_string(),
            target: "a.txt".to_string(),
            submitted: "12:34:56".to_string(),
            status: status.to_string(),
        }
    }

    /// **フォントを配る先と、DPI 変更で置き直す先が同じ集合であること。**
    ///
    /// 片方にだけ足すと、その部品だけ開いたときの DPI のまま取り残される。症状が出るのは
    /// **別 DPI のモニターへ動かしたときだけ**——一覧はモードレスで開きっぱなしになるので
    /// 実際に起こるが、同じ画面で見ている限り一度も現れないので目視では気づけない。
    #[test]
    fn every_control_is_both_fonted_and_relaid_out() {
        for dpi in [96u32, 144] {
            let laid: Vec<i32> = control_layout(dpi).iter().map(|e| e.0).collect();
            let mut unique = laid.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(
                unique.len(),
                laid.len(),
                "{dpi} DPI: control_layout に同じ id が 2 度出ている: {laid:?}"
            );
            for ctrl_id in ALL_CONTROL_IDS {
                assert!(
                    laid.contains(&ctrl_id),
                    "{dpi} DPI: id={ctrl_id} が control_layout に無い\
                     （フォントは配られるのに DPI 変更で置き直されない）"
                );
            }
            assert_eq!(
                laid.len(),
                ALL_CONTROL_IDS.len(),
                "{dpi} DPI: control_layout に ALL_CONTROL_IDS に無い id がある: {laid:?}"
            );
        }
    }

    /// **DPI 変更のあと窓ぜんぶを無効化していること。**
    ///
    /// ボタン帯（地と区切り線）は `DialogHandler::button_area_top` 経由の自前描画で、
    /// `SetWindowPos` では塗り直されない。しかも `register_and_create_window` のクラスは
    /// `style` を既定（0）で登録していて **`CS_HREDRAW` / `CS_VREDRAW` を持たない**ので、
    /// 大きさが変わっても既に描いてある領域は無効にならない——新しく露出した部分だけが
    /// 塗られ、**帯が途中で切れて残る**（2026-09-10 の目視で実際にそう見えた）。
    ///
    /// 症状が出るのは**別 DPI のモニターへ移したときだけ**で、レイアウトの数値を測る
    /// テストでは 1 つも捕まらない。だから書き方のほうを縛る。
    #[test]
    fn the_dpi_change_invalidates_the_whole_window() {
        // `include_str!` はバイト列をそのまま渡すので、`core.autocrlf` で CRLF に展開された
        // 作業ツリーでは `"\n    }\n"` が何にも当たらない。正規化しないと、落ちるのは検査対象では
        // なく下の `expect` になる（`toast_notification.rs` の `source()` と同じ理由）。
        let source: String = include_str!("job_list_dialog.rs").replace("\r\n", "\n");
        let source: &str = &source;
        const HEAD: &str =
            "fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT)";

        let start = source
            .find(HEAD)
            .expect("on_dpi_changed の定義が見つからない（署名を変えたらここも直すこと）");
        let body = &source[start + HEAD.len()..];
        let end = body
            .find("\n    }\n")
            .expect("on_dpi_changed の本体の終わりが見つからない");
        let body = &body[..end];

        assert!(
            body.contains("InvalidateRect"),
            "on_dpi_changed が窓を無効化していない。自前描画のボタン帯が古いまま残り、\
             別 DPI のモニターへ移したときだけ帯が途中で切れて見える: {body:?}"
        );
    }

    /// 置き場所がどの DPI でもクライアント領域に収まること。
    ///
    /// [`control_layout`] は作成時と DPI 変更時の**両方**が引く唯一の表なので、ここが崩れると
    /// 初期表示から壊れる。段ごとの切り捨てが入るスケール後の値で見る。
    #[test]
    fn every_control_stays_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client_w = s(DIALOG_CLIENT_WIDTH, dpi);
            let client_h = s(DIALOG_CLIENT_HEIGHT, dpi);
            for (ctrl_id, x, y, w, h) in control_layout(dpi) {
                assert!(
                    x >= 0 && y >= 0,
                    "{dpi} DPI: id={ctrl_id} が左上の外に出ている（{x}, {y}）"
                );
                assert!(
                    x + w <= client_w,
                    "{dpi} DPI: id={ctrl_id} が右端 {client_w} を {} はみ出している",
                    x + w - client_w
                );
                assert!(
                    y + h <= client_h,
                    "{dpi} DPI: id={ctrl_id} が下端 {client_h} を {} はみ出している",
                    y + h - client_h
                );
            }
        }
    }

    /// **ボタンがクライアント領域からはみ出さないこと。**
    ///
    /// 位置は [`DialogHelper::calc_right_aligned_buttons`] が決め、描画の幅は [`BUTTON_W`] が
    /// 決める——幅を 2 か所に持つと値がずれた瞬間に静かに壊れる。文字は切れないので、
    /// **文言の長さを測るテストでは捕まらない**。
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 2, dpi);
            assert_eq!(xs.len(), 2);
            for x in &xs {
                assert!(
                    *x >= 0,
                    "{dpi} DPI: ボタンがクライアント左端より外に出ている（x={x}）"
                );
                assert!(
                    x + width <= client,
                    "{dpi} DPI: ボタンがクライアント右端 {client} を {} はみ出している",
                    x + width - client
                );
            }
            assert!(
                xs[0] + width <= xs[1],
                "{dpi} DPI: 2 つのボタンが重なっている（{} と {}）",
                xs[0],
                xs[1]
            );
        }
    }

    /// 列の合計幅がリストの幅を超えないこと。超えると初期表示で横スクロールバーが出て、
    /// いちばん読みたい「対象」の右端が隠れる。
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
    /// 段ごとの切り捨てが入る。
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

    /// **中身が同じなら ListView を触らない。**
    ///
    /// [`REFRESH_INTERVAL_MS`] ごとに無条件で貼り直す実装だと、何も起きていない間じゅう選択が
    /// 消えて中止ボタンが押せなくなる。ここは実際の窓を作らずに済むよう、
    /// [`DialogState::apply_rows`] の早期 return を成立させている `JobRow` の等値比較そのものを
    /// 測る（窓が無ければ `GetDlgItem` が失敗して貼り直しは no-op になるので、
    /// 「触ったか」は窓なしでは観測できない）。
    #[test]
    fn identical_rows_compare_equal_so_the_refresh_is_skipped() {
        let before = vec![row(1, "実行中"), row(2, "待機中")];
        let same = vec![row(1, "実行中"), row(2, "待機中")];
        assert_eq!(before, same, "同じ内容の行が等値と判定されていない");

        let promoted = vec![row(1, "実行中"), row(2, "実行中")];
        assert_ne!(before, promoted, "状態の変化が等値比較で潰れている");

        let finished = vec![row(2, "待機中")];
        assert_ne!(before, finished, "行が減ったのに等値と判定されている");
    }

    /// **選択の復元は `JobId` で行う。**
    ///
    /// 行番号で覚えると、先頭が完了して 1 つ繰り上がった瞬間に**別のジョブ**が選ばれる
    /// （#1593 で利用者の接続を消したのと同じ形）。ここでは復元に使う索き方
    /// （`position(|row| row.id == id)`）が、番号のずれた並びでも正しい行を指すことを見る。
    #[test]
    fn the_selection_is_restored_by_job_id_not_by_row_index() {
        let before = [row(1, "実行中"), row(2, "待機中"), row(3, "待機中")];
        let selected = before[2].id;

        // 先頭が完了して消えた並び。同じ行番号 2 は今や別のジョブを指す。
        let after = [row(2, "実行中"), row(3, "待機中")];
        assert_ne!(
            after[2 - 1].id,
            after[0].id,
            "検査の前提が壊れている（並びがずれていない）"
        );

        let restored = after
            .iter()
            .position(|r| r.id == selected)
            .expect("選んでいたジョブがまだ居るのに見つからない");
        assert_eq!(after[restored].id, selected);
        assert_eq!(restored, 1, "行番号は 2 から 1 へずれている");
    }
}
