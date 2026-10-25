use crate::application::job_manager::JobId;
use crate::domain::file_system::ProgressInfo;
use crate::domain::finish_action::FinishAction;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, MARGIN_RIGHT, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{
    BASE_DPI, BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH,
};
use crate::presentation::dialogs::service::ProgressDialog;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

// レイアウト定数（96 DPI 基準）
const DIALOG_MARGIN_X: i32 = 12;
const OPERATION_LABEL_Y: i32 = 15;
const OPERATION_LABEL_H: i32 = 20;
const LABEL_TO_CONTENT_MARGIN: i32 = 8;
const LAYOUT_SHIFT: i32 = OPERATION_LABEL_H + LABEL_TO_CONTENT_MARGIN;
const ITEM_TEXT_Y: i32 = OPERATION_LABEL_Y + LAYOUT_SHIFT; // 43
const ITEM_TEXT_H: i32 = 20;
const PROGRESS_BAR_H: i32 = 20;
/// 転送速度・残り時間を出す行（#904）。値が無い間は空文字で高さだけ確保する。
const RATE_TEXT_H: i32 = 20;
const CANCEL_BUTTON_ID: i32 = 2; // IDCANCEL
/// カスケード表示の 1 段ぶんのずれ（96 DPI 基準、#2021）。
///
/// 進捗ダイアログはジョブごとに 1 枚出る（Concurrent レーンの検証・重複検索などは
/// Exclusive のコピーと同時に走る）。`DialogHelper::register_and_create_window` は窓を
/// **必ず親の中央**へ置くので、そのままだと 2 枚目が 1 枚目にぴったり重なって下が見えない。
/// `slot` 段目の窓は右下へこの値 × `slot` だけずらす。段は呼び出し側（`FileOperationController`）
/// が「開いている窓が使っていない最小の段」で決めるので、先に開いた窓が閉じた後に開く
/// 3 枚目は空いた段へ戻る。
const CASCADE_STEP: i32 = 24;
/// 速度・残り時間の行のコントロール id（100/101/102/103 は既存のラベル・バー）。
const RATE_TEXT_ID: i32 = 104;
/// 「完了時:」のラベルとコンボ（#1460）。ボタン帯の外の独立した行に置く（下の
/// レイアウト定数の注記を参照）。
const FINISH_LABEL_ID: i32 = 105;
const FINISH_COMBO_ID: i32 = 106;
const FINISH_LABEL_W: i32 = 72;
const FINISH_COMBO_W: i32 = 140;
/// コンボのドロップダウンを含めた高さ（項目は最大 4 つ）。
const FINISH_COMBO_DROP_H: i32 = 160;
/// 「完了時」の行の高さ（コンボの選択欄が収まる高さ）。
const FINISH_ROW_H: i32 = 24;
/// 行の中でラベルの文字をコンボの文字と揃えるためのずれ。
const FINISH_LABEL_DY: i32 = 4;

// 1ファイル用ダイアログのレイアウト定数（ファイル数バーなし、96 DPI 基準）
// ギャップ: op_label→item_text=8px, item_text→bar=8px, bar→rate=8px, rate→finish=8px,
// finish→separator=12px, separator→button=12px
//
// 「完了時」の行（#1460）は**ボタン帯の外**に置く。帯は `button_area_bg` で塗られるが、STATIC の
// 地は `WM_CTLCOLORSTATIC` でウィンドウの地（`static_bg_brush`）になり、2 色は別物
// （`dialog_theme` のテストが `assert_ne!` で表明している）。帯の中に置くとラベルの矩形だけが
// 違う色の箱として浮く。
const SINGLE_FILE_BYTES_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const SINGLE_FILE_RATE_Y: i32 = 99; // SINGLE_FILE_BYTES_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const SINGLE_FILE_FINISH_Y: i32 = 127; // SINGLE_FILE_RATE_Y(99) + RATE_TEXT_H(20) + 8
const SINGLE_FILE_CANCEL_Y: i32 = 175; // SINGLE_FILE_FINISH_Y(127) + FINISH_ROW_H(24) + 12 + 12
const SINGLE_FILE_DIALOG_HEIGHT: i32 = 217; // SINGLE_FILE_CANCEL_Y(175) + CANCEL_BUTTON_H(30) + 12

// 複数ファイル用ダイアログのレイアウト定数（ファイル数バー + バイトバー、96 DPI 基準）
const MULTI_FILE_COUNT_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const MULTI_FILE_BYTES_BAR_Y: i32 = 99; // MULTI_FILE_COUNT_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_RATE_Y: i32 = 127; // MULTI_FILE_BYTES_BAR_Y(99) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_FINISH_Y: i32 = 155; // MULTI_FILE_RATE_Y(127) + RATE_TEXT_H(20) + 8
const MULTI_FILE_CANCEL_Y: i32 = 203; // MULTI_FILE_FINISH_Y(155) + FINISH_ROW_H(24) + 12 + 12
const MULTI_FILE_DIALOG_HEIGHT: i32 = 245; // MULTI_FILE_CANCEL_Y(203) + CANCEL_BUTTON_H(30) + 12

// ── 共通ヘルパー ─────────────────────────────────────────────────────────────

fn create_operation_label(window: HWND, text: &str, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .text(text)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(OPERATION_LABEL_Y, dpi),
            control_width,
            scale_to_dpi(OPERATION_LABEL_H, dpi),
        )
        .id(100)
        .build()
        .unwrap_or_default()
}

fn create_item_text(window: HWND, dpi: u32) -> HWND {
    let ss_pathellipsis = 0x00008000u32;
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis))
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(ITEM_TEXT_Y, dpi),
            control_width,
            scale_to_dpi(ITEM_TEXT_H, dpi),
        )
        .id(101)
        .build()
        .unwrap_or_default()
}

/// 転送速度・残り時間の行を作る（#904）。値が出るまでは空文字のまま置いておく
/// （後から高さを変えるとボタン位置まで動くため、最初から場所を確保する）。
fn create_rate_text(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(RATE_TEXT_H, dpi),
        )
        .id(RATE_TEXT_ID)
        .build()
        .unwrap_or_default()
}

fn create_progress_bar_control(window: HWND, id: i32, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .class(w!("msctls_progress32"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1)) // PBS_SMOOTH
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(PROGRESS_BAR_H, dpi),
        )
        .id(id)
        .build()
        .unwrap_or_default()
}

fn create_cancel_button(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let x = DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];
    ControlBuilder::new(window, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("common-cancel"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect_raw(
            x,
            scale_to_dpi(y_base, dpi),
            scale_to_dpi(BUTTON_WIDTH, dpi),
            scale_to_dpi(BUTTON_HEIGHT, dpi),
        )
        .id(CANCEL_BUTTON_ID)
        .build()
        .unwrap_or_default()
}

/// 「完了時」のラベルとコンボの置き場所（`(id, x, y, w, h)`）。作成時も DPI 変更時もここから引く。
fn finish_action_layout(row_y: i32, dpi: u32) -> [(i32, i32, i32, i32, i32); 2] {
    let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
    [
        (
            FINISH_LABEL_ID,
            mx,
            scale_to_dpi(row_y + FINISH_LABEL_DY, dpi),
            scale_to_dpi(FINISH_LABEL_W, dpi),
            // 行の下端で止める（帯へはみ出さない）。
            scale_to_dpi(FINISH_ROW_H - FINISH_LABEL_DY, dpi),
        ),
        (
            FINISH_COMBO_ID,
            mx + scale_to_dpi(FINISH_LABEL_W + 4, dpi),
            scale_to_dpi(row_y, dpi),
            scale_to_dpi(FINISH_COMBO_W, dpi),
            scale_to_dpi(FINISH_COMBO_DROP_H, dpi),
        ),
    ]
}

/// 「完了時」のラベルとコンボを作り、予約を映すコンボとして台帳へ登録する（#1460）。
///
/// 予約はダイアログごとではなく**プロセスで 1 つ**——どのダイアログで変えても全部へ映る
/// （`finish_action::set_reservation`）。
fn create_finish_action_controls(window: HWND, row_y: i32, dpi: u32) {
    use crate::presentation::windows::finish_action;
    use windows::Win32::UI::WindowsAndMessaging::{CBS_DROPDOWNLIST, WS_VSCROLL};

    let [label, combo] = finish_action_layout(row_y, dpi);
    let _ = ControlBuilder::new(window, dpi)
        .text(&crate::fl!("finish-action-label"))
        .rect_raw(label.1, label.2, label.3, label.4)
        .id(label.0)
        .build();
    let Ok(combo) = ControlBuilder::new(window, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32))
        .rect_raw(combo.1, combo.2, combo.3, combo.4)
        .id(combo.0)
        .build()
    else {
        return;
    };
    finish_action::fill_combo(
        combo,
        crate::presentation::dialogs::finish_action_countdown_dialog::action_label,
    );
    finish_action::register_combo(combo);
}

/// DPI が変わったら「完了時」のラベルとコンボを置き直す。
fn place_finish_action_controls(window: HWND, row_y: i32, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;
    for (ctrl_id, x, y, w, h) in finish_action_layout(row_y, dpi) {
        // SAFETY: 自前の子コントロールを置き直すだけ。
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

/// コンボの選択が変わったら予約を書き換える（`CBN_SELCHANGE`）。
///
/// 処理中のまま閉じた窓がある（孤児が居る）プロセスでは予約が発火しないので、**選ばせて
/// 黙って何も起こさない**のではなく、選択を「何もしない」へ戻して `parent`（主窓）で知らせる。
fn handle_finish_action_command(window: HWND, parent: HWND, id: i32, code: u32) {
    use crate::presentation::windows::finish_action;
    use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, GetDlgItem};

    if id != FINISH_COMBO_ID || code != CBN_SELCHANGE {
        return;
    }
    // SAFETY: 自前の子コントロール。
    let Ok(combo) = (unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) }) else {
        return;
    };
    let Some(action) = finish_action::combo_selection(combo) else {
        return;
    };
    if action.is_reserved() && finish_action::has_orphans() {
        finish_action::set_reservation(FinishAction::None);
        post_app_message(
            parent,
            AppMessage::FinishActionNotice {
                message: crate::fl!("finish-action-unavailable"),
            },
        );
        return;
    }
    finish_action::set_reservation(action);
}

/// 窓が壊れる前に、コンボの登録を外す。
fn unregister_finish_action_combo(window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;
    // SAFETY: `WM_DESTROY` の時点では子はまだ生きている。
    if let Ok(combo) = unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) } {
        crate::presentation::windows::finish_action::unregister_combo(combo);
    }
}

/// 窓を `slot` 段ぶん右下へずらす（[`CASCADE_STEP`]）。`slot == 0` は親の中央のままで触らない。
///
/// `show()` の直後、まだ非表示（`reveal()` 前）のうちに呼ぶので、動かしてもちらつかない。
fn cascade(window: HWND, slot: usize, dpi: u32) {
    if slot == 0 {
        return;
    }
    let offset = scale_to_dpi(CASCADE_STEP, dpi) * slot as i32;
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        if GetWindowRect(window, &mut rect).is_err() {
            return;
        }
        let _ = SetWindowPos(
            window,
            None,
            rect.left + offset,
            rect.top + offset,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 転送の中止を親へ投函し、項目テキストを「キャンセル処理中...」に替える。
///
/// **利用者が中止へ辿り着く入口は 2 つ**——「キャンセル」ボタン（`on_command`）と、タイトル
/// バーの X / Alt+F4（`WM_CLOSE` → `on_close`, #2037）——で、どちらもここへ落ちる。窓はここでは
/// 閉じない。閉じるのは完了通知を受けた `close_progress_dialog` → [`close`] だけで、中止が効いた
/// かどうかは、その通知が来るまで「キャンセル処理中...」の窓が残ることで見える。
///
/// [`close`]: MultiFileProgressDialog::close
fn handle_cancel_click(item_text: HWND, parent: HWND, job_id: JobId) {
    post_app_message(parent, AppMessage::FileOpCancel { job_id });
    unsafe {
        let text = crate::fl!("progress-dialog-cancelling");
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

fn update_bytes_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    let (range, pos) = if let Some(pos) =
        (info.processed_bytes.min(info.total_bytes) * 1000).checked_div(info.total_bytes)
    {
        (1000usize, pos as usize)
    } else {
        (0, 0)
    };
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(range as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos)), None);
    }
}

fn update_count_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(info.total_items as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(info.processed_items)), None);
    }
}

fn set_item_text(item_text: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

/// 窓の作成に失敗したとき、窓へ渡した `Rc` の持ち分を**必要なときだけ**戻す（#2036）。
///
/// **無条件に回収してはいけない。** 作成の失敗は 2 通りあって、持ち分の行方が逆になる:
///
/// - **`WM_CREATE` へ到達する前の失敗**（クラス登録・`CreateWindowExW` 自体の失敗）——
///   [`dialog_wnd_proc`] は 1 度も走っていないので、ここで戻さないと持ち分が漏れる。
/// - **`on_create` が `-1` を返した失敗**——Win32 はこのとき窓を破棄してから
///   `CreateWindowExW` を失敗として返す。その破棄で `WM_DESTROY` が走り、非モーダル経路が
///   **既に `Rc::from_raw` している**（[`DialogHandler::is_modal`] の doc）。もう一度戻すと
///   二重解放になる（PR#2035 で `job_list_dialog` が実際に踏んだ形）。
///
/// 見分けは `destroyed`——`WM_DESTROY` が走ったかどうか——だけで付ける。`job_list_dialog` の
/// `Rc::downgrade` 見張りは**ここでは使えない**。こちらはダイアログのオブジェクト側も
/// 強参照を持つので、`strong_count > 0` が常に真になって判別器として死ぬ。
///
/// 現状この 2 つ目の経路へは到達しない（どちらの `on_create` も `-1` を返さず、コントロール
/// 生成の失敗を `unwrap_or_default()` で握り潰している）。到達可能になるのはそこへエラー処理を
/// 足したときで、そのとき壊れないように今の形にしてある。
fn reclaim_window_share<T>(destroyed: bool, state_ptr: *const RefCell<T>) {
    if destroyed {
        return;
    }
    // SAFETY: `WM_DESTROY` が走っていない＝窓へ渡した持ち分はまだ誰も回収していない。
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

/// 窓が生きている間だけ配られる、コントロールの `HWND` の写し（#2036）。
///
/// **借用をここで閉じるためにある。** 状態への `Ref` をそのまま返すと、`SetWindowTextW` や
/// `SendMessageW`——どちらも子コントロールへ**同期で**届く——を借用したまま跨ぐことになる。
/// その最中に親へ返ってくるメッセージを [`dialog_wnd_proc`] が処理しようとすると
/// `try_borrow_mut()` に失敗し、黙って `DefWindowProcW` へ落ちる。
///
/// `count_bar` はファイル数バーで、1 ファイル用ダイアログには存在しない（常に null。
/// あちらは読まない）。
#[derive(Clone, Copy)]
struct LiveHandles {
    window: HWND,
    count_bar: HWND,
    bytes_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
}

// ── 1ファイル用ダイアログ ────────────────────────────────────────────────────

struct SingleFileDialogState {
    window: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// 窓が `WM_DESTROY` を受けたか。**「窓はもう無い」を表すのはここ 1 か所だけ**（#2036）。
    ///
    /// 窓の死を知っているのは窓自身しかいない。生ポインタは破棄されても null にならないので、
    /// `is_null()` を何度数えても窓の死は分からず、ガードが素通りする。
    destroyed: bool,
}

impl DialogHandler for SingleFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, SINGLE_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, SINGLE_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, SINGLE_FILE_CANCEL_Y, dpi);
        create_finish_action_controls(window, SINGLE_FILE_FINISH_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[
                100,
                101,
                103,
                RATE_TEXT_ID,
                CANCEL_BUTTON_ID,
                FINISH_LABEL_ID,
                FINISH_COMBO_ID,
            ],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        handle_finish_action_command(window, self.parent, id, code);
        LRESULT(0)
    }

    /// タイトルバーの X / Alt+F4 は「キャンセル」ボタンと同じ意味にする（#2037）。
    ///
    /// 既定の `on_close` は窓を壊すだけで転送は走り続け、**同じ形の窓でエクスプローラーと意味が
    /// 逆**になっていた（23GB のコピーが見えないまま完走した実測が Issue にある）。ここでは
    /// 中止を投函するだけで**窓は壊さない**——壊すのは完了通知から来る [`close`] で、そちらは
    /// `WM_CLOSE` を通らない（通すと完了のたびに中止を投函する形になる）。
    ///
    /// [`close`]: SingleFileProgressDialog::close
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        handle_cancel_click(self.item_text, self.parent, self.job_id);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(SINGLE_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    100,
                    101,
                    103,
                    RATE_TEXT_ID,
                    CANCEL_BUTTON_ID,
                    FINISH_LABEL_ID,
                    FINISH_COMBO_ID,
                ],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動する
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
        }

        // 子コントロールを新しい DPI に合わせて再配置する
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(SINGLE_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            place_finish_action_controls(window, SINGLE_FILE_FINISH_Y, dpi);
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        unregister_finish_action_combo(window);
        // ここから先、このダイアログのハンドルはどれも無効（#2036）。窓の死をオブジェクト側へ
        // 伝えられるのはこの 1 点だけで、以降 `live()` が何も配らなくなる。
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct SingleFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// カスケード表示の段（[`CASCADE_STEP`]）。
    slot: usize,
    /// 窓と**共有**する状態（#2036）。
    ///
    /// 生ポインタではなく強参照で持つ。非モーダルなので窓は `WM_DESTROY` で自分の持ち分を
    /// 手放すが、こちらの持ち分が残るので**割り当ては生き続ける**——覗きに行っても解放済みの
    /// メモリを読むことはない。窓が死んだかどうかは [`SingleFileDialogState::destroyed`] が
    /// 別に持つ。
    ///
    /// 窓のハンドルもここ（`state.window`）を唯一の出どころにする。別に控えると、窓が壊れた
    /// 後も生き残る 2 つ目の出どころができ、再利用された `HWND` へ `ShowWindow` や
    /// `SendMessageW` を投げうる。
    state: Option<Rc<RefCell<SingleFileDialogState>>>,
}

impl SingleFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId, slot: usize) -> Self {
        Self {
            parent,
            job_id,
            slot,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSingleFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(SingleFileDialogState {
            window: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(SINGLE_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<SingleFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))
        .map(|window| cascade(window, self.slot, dpi))?;

        self.state = Some(state);
        Ok(())
    }

    /// 窓が生きている間だけ、コントロールのハンドルを写して返す（#2036）。
    ///
    /// **窓へ触る 5 つのメソッドは全部ここを通る。** 「窓はもう無い」の判断をこの 1 点へ
    /// 畳んであるので、破棄後のハンドルが Win32 へ渡る経路が残らない。借用もここで閉じる
    /// （[`LiveHandles`] の doc）。
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            // 1 ファイル用にファイル数バーは無い。
            count_bar: HWND::default(),
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_bytes_bar(h.bytes_bar, info);
        set_item_text(h.item_text, &info.current_item_name);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // 借用は `live()` の中で閉じてある。`DestroyWindow` から `WM_DESTROY` が同期で届き、
        // 状態を**可変**借用するので、跨いで持っていると詰まる。
        //
        // `WM_CLOSE` は送らない（#2037）。あれは利用者の X / Alt+F4 の入口で、`on_close` が中止を
        // 投函する。完了で閉じるこちらは、既定の `on_close` がしていた破棄だけを直接行う。
        DialogHelper::restore_parent_and_close(h.window);
    }
}

impl ProgressDialog for SingleFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

// ── 複数ファイル用ダイアログ ─────────────────────────────────────────────────

struct MultiFileDialogState {
    window: HWND,
    count_progress_bar: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// 窓が `WM_DESTROY` を受けたか。意味は [`SingleFileDialogState::destroyed`] と同じ。
    destroyed: bool,
}

impl DialogHandler for MultiFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.count_progress_bar =
            create_progress_bar_control(window, 102, MULTI_FILE_COUNT_BAR_Y, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, MULTI_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, MULTI_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, MULTI_FILE_CANCEL_Y, dpi);
        create_finish_action_controls(window, MULTI_FILE_FINISH_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[
                100,
                101,
                102,
                103,
                RATE_TEXT_ID,
                CANCEL_BUTTON_ID,
                FINISH_LABEL_ID,
                FINISH_COMBO_ID,
            ],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        handle_finish_action_command(window, self.parent, id, code);
        LRESULT(0)
    }

    /// X / Alt+F4 を「キャンセル」と同じ意味にする（[`SingleFileDialogState::on_close`] と同じ
    /// 理由, #2037）。窓は壊さない。
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        handle_cancel_click(self.item_text, self.parent, self.job_id);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(MULTI_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    100,
                    101,
                    102,
                    103,
                    RATE_TEXT_ID,
                    CANCEL_BUTTON_ID,
                    FINISH_LABEL_ID,
                    FINISH_COMBO_ID,
                ],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動する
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
        }

        // 子コントロールを新しい DPI に合わせて再配置する
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 102) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_COUNT_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(MULTI_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            place_finish_action_controls(window, MULTI_FILE_FINISH_Y, dpi);
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        unregister_finish_action_combo(window);
        // ここから先、このダイアログのハンドルはどれも無効（#2036）。窓の死をオブジェクト側へ
        // 伝えられるのはこの 1 点だけで、以降 `live()` が何も配らなくなる。
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct MultiFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// カスケード表示の段（[`CASCADE_STEP`]）。
    slot: usize,
    /// 窓と共有する状態。持ち方の理由は [`SingleFileProgressDialog::state`] と同じ（#2036）。
    state: Option<Rc<RefCell<MultiFileDialogState>>>,
}

impl MultiFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId, slot: usize) -> Self {
        Self {
            parent,
            job_id,
            slot,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerMultiFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(MultiFileDialogState {
            window: HWND::default(),
            count_progress_bar: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(MULTI_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<MultiFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))
        .map(|window| cascade(window, self.slot, dpi))?;

        self.state = Some(state);
        Ok(())
    }

    /// 窓が生きている間だけ、コントロールのハンドルを写して返す。
    /// 役割は [`SingleFileProgressDialog::live`] と同じ（#2036）。
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            count_bar: state.count_progress_bar,
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_count_bar(h.count_bar, info);
        update_bytes_bar(h.bytes_bar, info);
        set_item_text(h.item_text, &info.current_item_name);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // 借用は `live()` の中で閉じてあり、`WM_CLOSE` は送らない
        // （[`SingleFileProgressDialog::close`] と同じ理由, #2037）。
        DialogHelper::restore_parent_and_close(h.window);
    }
}

impl ProgressDialog for MultiFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::ByteProgressScope;
    use crate::presentation::windows::main_window::app_message::{WM_APP_DISPATCH, from_lparam};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetWindowTextW, IsWindow, MSG, PM_REMOVE, PeekMessageW, WM_CLOSE,
    };

    fn progress(name: &str) -> ProgressInfo {
        ProgressInfo {
            total_items: 10,
            processed_items: 3,
            total_bytes: 1000,
            processed_bytes: 300,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        }
    }

    fn window_text(control: HWND) -> String {
        let mut buffer = [0u16; 256];
        // SAFETY: `control` は本モジュールが作った生存中のコントロール。
        let len = unsafe { GetWindowTextW(control, &mut buffer) };
        String::from_utf16_lossy(&buffer[..len as usize])
    }

    /// このスレッドのキューに溜まった `AppMessage` を全部回収する。
    ///
    /// 検証の親は `HWND(null)` なので、`post_app_message` の `PostMessageW` は**スレッド
    /// メッセージ**として積まれる（`modal_pump` が捕まえるのは `ShowModalDialog` /
    /// `NotifyUser` の 2 つだけで、`FileOpCancel` はそのまま流れる）。`hwnd = None` の
    /// `PeekMessageW` がそれを拾う。回収した `Box` は `from_lparam` で戻し、漏らさない。
    ///
    /// **操作の前にも 1 度呼んで空にすること**——`--test-threads=1` では全テストが同じ
    /// スレッドで走り、キューを共有する。
    fn take_posted_app_messages() -> Vec<AppMessage> {
        let mut taken = Vec::new();
        let mut msg = MSG::default();
        // SAFETY: 自スレッドのキューから、本モジュールが投函した `WM_APP_DISPATCH` だけを
        // 取り出す。`lParam` は `post_app_message` が `Box::into_raw` した所有権。
        while unsafe { PeekMessageW(&mut msg, None, WM_APP_DISPATCH, WM_APP_DISPATCH, PM_REMOVE) }
            .as_bool()
        {
            taken.push(unsafe { from_lparam(msg.lParam) });
        }
        taken
    }

    fn open_multi() -> MultiFileProgressDialog {
        open_multi_at(0)
    }

    fn open_multi_at(slot: usize) -> MultiFileProgressDialog {
        let mut dialog = MultiFileProgressDialog::new(HWND::default(), JobId::from_raw(1), slot);
        dialog
            .show("検証", "コピー", HFONT::default())
            .expect("検証用の進捗ダイアログを作れない");
        dialog
    }

    fn open_single() -> SingleFileProgressDialog {
        let mut dialog = SingleFileProgressDialog::new(HWND::default(), JobId::from_raw(1), 0);
        dialog
            .show("検証", "コピー", HFONT::default())
            .expect("検証用の進捗ダイアログを作れない");
        dialog
    }

    /// **どちらのダイアログも `Send` になっていないこと（#2036 のレビュー P1）。**
    ///
    /// 中身は `Rc<RefCell<…>>` で、参照カウントも借用状態も非アトミック。`Send` になると
    /// **`Box<dyn ProgressDialog>` を別スレッドへ move して drop するだけの safe なコードで
    /// 未定義動作へ到達できる**——`Drop` もクローンも `unsafe` ブロックを通らないので、
    /// 危険が見えるところに現れない。
    ///
    /// 検査は**コンパイル時**に効く。`A` を推論させたとき、対象が `Send` なら下の 2 つの
    /// impl がどちらも当てはまって曖昧になり、コンパイルが通らない。`Send` でなければ
    /// 一意に決まる。**`unsafe impl` を書き戻したときだけでなく、フィールドが全部 `Send` な
    /// 型へ置き換わった場合にも落ちる**ので、綴りを探す検査より広く効く。
    const _: fn() = || {
        trait ThisTypeMustNotBeSend<A> {
            fn check() {}
        }
        impl<T: ?Sized> ThisTypeMustNotBeSend<()> for T {}
        impl<T: ?Sized + Send> ThisTypeMustNotBeSend<u8> for T {}

        let _ = <SingleFileProgressDialog as ThisTypeMustNotBeSend<_>>::check;
        let _ = <MultiFileProgressDialog as ThisTypeMustNotBeSend<_>>::check;
    };

    /// **窓が壊れても状態の割り当ては生き続けること（#2036 の本体）。**
    ///
    /// 非モーダルなので `WM_DESTROY` が窓の持ち分を手放す。ダイアログのオブジェクトが自分の
    /// 持ち分を持っていなければ、そこで割り当てごと消え、以後 `set_progress` が触るのは
    /// **解放済みメモリ**になる——これが直そうとしている欠陥そのもの。
    ///
    /// 観測は `Weak` で行う。強参照が 0 になっても `Weak` は割り当てを生かしたままなので、
    /// **解放後でも数を読める**（生ポインタを覗いて確かめることはできない）。
    #[test]
    fn the_dialog_keeps_the_state_alive_after_its_window_dies() {
        let dialog = open_multi();

        let ownership = Rc::downgrade(dialog.state.as_ref().expect("show() が状態を残していない"));
        assert_eq!(
            ownership.strong_count(),
            2,
            "持ち分は窓とダイアログの 2 本のはず"
        );

        let window = dialog.live().expect("窓が生きていない").window;
        // SAFETY: 本モジュールが作った生存中の窓を、このスレッドから壊す。
        unsafe {
            let _ = DestroyWindow(window);
        }

        assert_eq!(
            ownership.strong_count(),
            1,
            "窓が壊れたときに割り当てまで消えている。\
             ダイアログ側が持ち分を持たない設計（生ポインタだけ）へ戻ると、以後の\
             `set_progress` は解放済みメモリを読む"
        );
    }

    /// **窓が壊れたら、以後ハンドルは 1 つも配られないこと（複数ファイル用）。**
    ///
    /// 窓の死を知っているのは窓自身だけなので、`on_destroy` がそれを状態へ書き取り、
    /// `live()` がそれを見る。この 2 つのどちらが欠けても、破棄済みの `HWND` が Win32 へ
    /// 渡る（`HWND` は再利用されるので、無害な no-op に落ちる保証は無い）。
    #[test]
    fn a_multi_file_dialog_hands_out_no_handles_once_its_window_dies() {
        let mut dialog = open_multi();

        let live = dialog
            .live()
            .expect("窓が生きている間はハンドルが配られるはず");
        // SAFETY: 本モジュールが作った生存中の窓。
        unsafe {
            let _ = DestroyWindow(live.window);
        }

        assert!(
            !unsafe { IsWindow(Some(live.item_text)) }.as_bool(),
            "コントロールがまだ生きている。この後の検査の前提が崩れる"
        );
        assert!(
            dialog.live().is_none(),
            "窓が壊れた後もハンドルを配っている。\
             `on_destroy` が窓の死を記録していないか、`live()` がそれを見ていない"
        );

        // 窓へ触る 5 つの入口が実際に `live()` を通ること。**呼んで落ちないことは根拠に
        // ならない**（破棄済み `HWND` への Win32 呼び出しはたいてい黙って失敗する）ので、
        // 守っているのは上の `live().is_none()` と、5 つが `live()` の 1 点しか持たない形。
        dialog.set_progress(&progress("破棄後"));
        dialog.set_operation_label("破棄後");
        dialog.set_rate("破棄後");
        dialog.reveal();
        dialog.close();
    }

    /// 1 ファイル用も同じであること。2 つのダイアログは別々に同じ形を持っているので、
    /// 片方だけ直す事故を検査で塞ぐ。
    #[test]
    fn a_single_file_dialog_hands_out_no_handles_once_its_window_dies() {
        let mut dialog = open_single();

        let live = dialog
            .live()
            .expect("窓が生きている間はハンドルが配られるはず");
        // SAFETY: 本モジュールが作った生存中の窓。
        unsafe {
            let _ = DestroyWindow(live.window);
        }

        assert!(
            dialog.live().is_none(),
            "窓が壊れた後もハンドルを配っている"
        );

        dialog.set_progress(&progress("破棄後"));
        dialog.set_operation_label("破棄後");
        dialog.set_rate("破棄後");
        dialog.reveal();
        dialog.close();
    }

    /// **対照——生きている窓では、配られたハンドルが本物のコントロールを指すこと。**
    ///
    /// これが無いと、上の 2 本は「`live()` が常に `None` を返す」実装でも緑になる
    /// （＝進捗が 1 度も出ないダイアログ）。書いた文字が読み戻せることで、`live()` の
    /// 通り道が実物であることを裏取りする。
    #[test]
    fn a_live_dialog_actually_writes_through_the_handles_it_hands_out() {
        let mut dialog = open_multi();

        dialog.set_progress(&progress("測定用の項目名"));
        dialog.set_operation_label("測定用の操作");
        dialog.set_rate("測定用の速度");

        let live = dialog.live().expect("窓が生きていない");
        assert_eq!(window_text(live.item_text), "測定用の項目名");
        assert_eq!(window_text(live.operation_label), "測定用の操作");
        assert_eq!(window_text(live.rate_text), "測定用の速度");

        dialog.close();
    }

    /// **タイトルバーの X（`WM_CLOSE`）が「キャンセル」ボタンと同じ意味であること（#2037）。**
    ///
    /// 既定の `on_close` は窓を壊すだけで、転送は見えないまま走り続ける（23GB のコピーが
    /// 完走した実測が Issue にある）。守るのは 3 点——中止が**投函される**こと、窓が
    /// **残る**こと（閉じるのは完了通知）、項目テキストが「キャンセル処理中...」になること。
    /// `on_close` の上書きを外すと 3 つとも落ちる。
    #[test]
    fn closing_from_the_title_bar_requests_cancel_and_keeps_the_window_open() {
        crate::tests::i18n::init_i18n();
        let dialog = open_multi();
        let _ = take_posted_app_messages();

        let live = dialog.live().expect("窓が生きていない");
        // SAFETY: 本モジュールが作った生存中の窓へ、X を押したのと同じメッセージを送る。
        unsafe {
            let _ = SendMessageW(live.window, WM_CLOSE, None, None);
        }

        let posted = take_posted_app_messages();
        assert!(
            matches!(
                posted.as_slice(),
                [AppMessage::FileOpCancel { job_id }] if *job_id == JobId::from_raw(1)
            ),
            "X で中止が投函されていない（投函 {} 件）。\
             `on_close` が既定のままなら窓が消えるだけで転送は最後まで走る",
            posted.len()
        );
        assert!(
            dialog.live().is_some(),
            "X で窓が壊れている。閉じるのは完了通知（`close()`）の仕事で、\
             中止が効くまでは「キャンセル処理中...」を見せたまま残す"
        );
        assert_eq!(
            window_text(live.item_text),
            crate::fl!("progress-dialog-cancelling"),
            "X で項目テキストが「キャンセル処理中...」になっていない"
        );

        // 窓は残る仕様なので、検証の後始末として完了の経路で壊す。
        let mut dialog = dialog;
        dialog.close();
    }

    /// 1 ファイル用も同じであること（`on_close` は 2 つの impl に別々にある）。
    #[test]
    fn a_single_file_dialog_treats_the_title_bar_close_as_cancel_too() {
        crate::tests::i18n::init_i18n();
        let dialog = open_single();
        let _ = take_posted_app_messages();

        let live = dialog.live().expect("窓が生きていない");
        // SAFETY: 本モジュールが作った生存中の窓。
        unsafe {
            let _ = SendMessageW(live.window, WM_CLOSE, None, None);
        }

        let posted = take_posted_app_messages();
        assert!(
            matches!(
                posted.as_slice(),
                [AppMessage::FileOpCancel { job_id }] if *job_id == JobId::from_raw(1)
            ),
            "1 ファイル用の X で中止が投函されていない（投函 {} 件）",
            posted.len()
        );
        assert!(dialog.live().is_some(), "1 ファイル用の X で窓が壊れている");
        assert_eq!(
            window_text(live.item_text),
            crate::fl!("progress-dialog-cancelling")
        );

        let mut dialog = dialog;
        dialog.close();
    }

    /// **完了で閉じる `close()` は窓を壊すだけで、中止を投函しないこと（#2037 の裏面）。**
    ///
    /// `close()` が `WM_CLOSE` を送る形のままだと、上で `on_close` を中止に変えた瞬間、
    /// **完了のたびに中止を投函し、窓は閉じなくなる**。利用者の閉じる操作と完了の閉じる処理は
    /// 別の入口でなければならない。
    #[test]
    fn a_programmatic_close_destroys_the_window_without_requesting_cancel() {
        let mut dialog = open_multi();
        let _ = take_posted_app_messages();

        dialog.close();

        assert!(
            dialog.live().is_none(),
            "`close()` で窓が壊れていない。`WM_CLOSE` 経由のままで `on_close` に吸われている"
        );
        let posted = take_posted_app_messages();
        assert!(
            posted.is_empty(),
            "完了で閉じるだけなのに中止が {} 件投函されている",
            posted.len()
        );
    }

    /// **`slot` 段目の窓は右下へ `CASCADE_STEP` × 段ずれること（#2021）。**
    ///
    /// `cascade()` の本体は `slot > 0` でしか走らない。`slot = 0` だけで作るテストは早期 return
    /// を通るだけなので、符号や `left` / `top` の取り違え、`SetWindowPos` の引数順の崩れが
    /// 入っても緑のまま——実際に 2 枚開いて座標差を測る。親は無い（`HWND::default()`）ので
    /// DPI は `BASE_DPI`、段 0 の位置は `center_in_parent` が親無しで返す値になるが、比べるのは
    /// **差**だけなので基準がどこでも成立する。
    #[test]
    fn a_dialog_in_a_later_slot_is_shifted_down_and_right_by_the_cascade_step() {
        let mut base = open_multi_at(0);
        let mut shifted = open_multi_at(2);
        let rect_of = |dialog: &MultiFileProgressDialog| {
            let window = dialog.live().expect("窓が生きていない").window;
            let mut rect = windows::Win32::Foundation::RECT::default();
            // SAFETY: `window` は本モジュールが作った生存中の窓。
            unsafe { GetWindowRect(window, &mut rect) }.expect("GetWindowRect");
            rect
        };
        let base_rect = rect_of(&base);
        let shifted_rect = rect_of(&shifted);
        let expected = scale_to_dpi(CASCADE_STEP, BASE_DPI) * 2;

        assert_eq!(
            (
                shifted_rect.left - base_rect.left,
                shifted_rect.top - base_rect.top
            ),
            (expected, expected),
            "段 2 の窓は段 0 から右下へ CASCADE_STEP × 2 ずれる"
        );
        assert_eq!(
            (
                shifted_rect.right - shifted_rect.left,
                shifted_rect.bottom - shifted_rect.top
            ),
            (
                base_rect.right - base_rect.left,
                base_rect.bottom - base_rect.top
            ),
            "ずらしても大きさは変わらない（SWP_NOSIZE）"
        );

        base.close();
        shifted.close();
    }

    /// **「完了時」のラベルとコンボはボタン帯の外（区切り線より上）にあること（#1460）。**
    ///
    /// 帯は `button_area_bg` で塗られ、STATIC の地はウィンドウの地になる。帯の中へ戻すと
    /// ラベルの矩形だけが違う色の箱として浮く（どの DPI でも同じ）。コンボの選択欄の高さ
    /// （[`FINISH_ROW_H`]）までで比べる——ドロップダウンを含めた高さは閉じている間は描かれない。
    #[test]
    fn the_finish_action_row_stays_above_the_button_area() {
        for dpi in [96u32, 144, 192] {
            for (row_y, cancel_y, which) in [
                (SINGLE_FILE_FINISH_Y, SINGLE_FILE_CANCEL_Y, "1 ファイル用"),
                (MULTI_FILE_FINISH_Y, MULTI_FILE_CANCEL_Y, "複数ファイル用"),
            ] {
                let band_top =
                    scale_to_dpi(cancel_y, dpi) - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, dpi);
                let [label, combo] = finish_action_layout(row_y, dpi);
                assert!(
                    label.2 + label.4 <= band_top,
                    "{which} @{dpi}: ラベルが帯に入っている"
                );
                assert!(
                    combo.2 + scale_to_dpi(FINISH_ROW_H, dpi) <= band_top,
                    "{which} @{dpi}: コンボが帯に入っている"
                );
            }
        }
    }

    /// **「完了時」の予約はプロセスで 1 つで、どの進捗ダイアログで変えても全部へ映ること（#1460）。**
    ///
    /// 進捗ダイアログはジョブごとに 1 枚出る（#2021）。片方で選んだ予約がもう片方の表示に
    /// 映らないと、「何もしない」と出ている窓の裏でシャットダウンが予約されたままになる。
    /// 閉じた窓のコンボが登録に残らないことも合わせて見る（残ると、破棄済みの `HWND` へ
    /// 予約の変更を送り続ける）。
    #[test]
    fn a_finish_action_chosen_in_one_dialog_shows_in_every_dialog() {
        use crate::domain::finish_action::FinishAction;
        use crate::presentation::windows::finish_action;
        use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, GetDlgItem, WM_COMMAND};

        finish_action::reset_for_test();
        let mut multi = open_multi();
        let mut single = open_single();
        let combo_of = |window: HWND| {
            // SAFETY: 生存中の自前の窓の子。
            unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) }.expect("「完了時」のコンボが無い")
        };
        let multi_window = multi.live().expect("窓が生きていない").window;
        let single_window = single.live().expect("窓が生きていない").window;
        let multi_combo = combo_of(multi_window);
        let single_combo = combo_of(single_window);
        assert_eq!(
            finish_action::combo_selection(single_combo),
            Some(FinishAction::None),
            "初期値は「何もしない」"
        );

        // 利用者がコンボで選んだのと同じ形: 選択を変え、`CBN_SELCHANGE` を親へ届ける。
        finish_action::select_in_combo(multi_combo, FinishAction::Shutdown);
        // SAFETY: 生存中の自前の窓へ同期で送る。
        unsafe {
            SendMessageW(
                multi_window,
                WM_COMMAND,
                Some(WPARAM(
                    (FINISH_COMBO_ID as usize) | ((CBN_SELCHANGE as usize) << 16),
                )),
                Some(LPARAM(multi_combo.0 as isize)),
            );
        }
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        assert_eq!(
            finish_action::combo_selection(single_combo),
            Some(FinishAction::Shutdown),
            "もう片方のダイアログに予約が映っていない"
        );

        // 閉じた窓は登録から外れる。
        assert_eq!(finish_action::registered_combo_count(), 2);
        multi.close();
        assert_eq!(
            finish_action::registered_combo_count(),
            1,
            "閉じた窓のコンボが登録に残っている"
        );
        single.close();
        assert_eq!(finish_action::registered_combo_count(), 0);
        finish_action::reset_for_test();
    }
}
