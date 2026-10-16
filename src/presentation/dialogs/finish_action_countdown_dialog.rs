//! ジョブ完了時アクションのカウントダウン（#1460）。
//!
//! 予約した電源操作（スリープ / 休止 / シャットダウン）を、全窓のジョブが落ち着いてから
//! [`COUNTDOWN_SECONDS`] 秒後に実行する。［今すぐ実行］で待たずに、［キャンセル］で予約ごと
//! 取り消す。誰も操作しなければ、残りが 0 秒になった時点で実行する。
//!
//! # 自分で閉じた以外の破棄は取り消し
//!
//! この窓は主窓が所有する（owned popup）ので、主窓が壊れると一緒に壊れる。そのとき通るのは
//! `on_destroy` だけで、取り消しも実行も走らない。予約だけが残ると、どのコンボにも表示されない
//! まま、後日の別のコピーの完了で思いがけずカウントダウンが出る。そこで、窓が自分で閉じた
//! （取り消し・実行・中断）印が無いまま壊れたら、取り消しとして予約を外す。
//!
//! # モードレスでなければならない
//!
//! ジョブ一覧（`job_list_dialog`）と同じ理由。開いている間もジョブの投入・完了は進む
//! （列の次のステップ・新しく始めたコピー）ので、`AppMessage` を処理し続ける必要があり、
//! モーダルループで開くと `&mut WindowState` を跨いで再入する。
//!
//! # 1 秒ごとに見直す
//!
//! 判定は [`finish_action::tick_decision`]（純関数）。材料はどれも `WindowState` を覗かずに
//! 読める——予約と「全窓が落ち着いているか」は台帳、モーダルの有無は主窓の有効状態。
//!
//! - 予約が外れた・ジョブが再び走り出した → 窓を閉じて待ちへ戻る（予約は残す。次に全窓が
//!   落ち着いたとき、台帳がもう一度見直しを投函する）。
//! - どれかの主窓がモーダルで無効 → 秒数を止める。主窓を無効化する、利用者の判断を待つ画面
//!   （エラー・転送レポート・同期のプレビュー）が出たまま電源を落とさない。**主窓以外を owner に
//!   したモーダルは主窓を無効化しないので、この判定には掛からない。**
//! - 0 秒 → 実行。
//!
//! [`COUNTDOWN_SECONDS`]: crate::presentation::windows::finish_action::COUNTDOWN_SECONDS
//! [`finish_action::tick_decision`]: crate::presentation::windows::finish_action::tick_decision

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, DestroyWindow, GetDlgItem, IsChild, IsDialogMessageW, IsWindow, KillTimer,
    MSG, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW,
    WINDOW_EX_STYLE, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

use crate::domain::finish_action::FinishAction;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::finish_action::{self, COUNTDOWN_SECONDS, Tick};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// 1 秒ごとのタイマー（この窓自身の名前空間）。
const TICK_TIMER_ID: usize = 1;
const TICK_INTERVAL_MS: u32 = 1000;

/// 開いている窓へ「数え直し」を頼む私信（[`open`] が既存の窓に送る）。この窓のクラスにしか
/// 送らない。
const WM_FINISH_RESTART: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

const ID_MESSAGE: i32 = 100;
const ID_BTN_EXECUTE_NOW: i32 = 101;
/// 取り消し。`Esc` は `IsDialogMessageW` が `IDCANCEL` として届けるので、この id で受ける。
const ID_BTN_CANCEL: i32 = id::ID_CANCEL;

// レイアウト（96 DPI 基準）。
const DIALOG_CLIENT_WIDTH: i32 = 440;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const MESSAGE_Y: i32 = 16;
/// 本文は 3 行ぶん（操作名と秒数の 1 行 ＋ 停止理由・取り消し方の 2 行）。
const MESSAGE_H: i32 = 60;
const BUTTON_AREA_TOP: i32 = MESSAGE_Y + MESSAGE_H + 14;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// フォントを配る先と、DPI が変わったときに置き直す先（同じ集合でなければならない）。
const ALL_CONTROL_IDS: [i32; 3] = [ID_MESSAGE, ID_BTN_EXECUTE_NOW, ID_BTN_CANCEL];

fn control_layout(dpi: u32) -> [(i32, i32, i32, i32, i32); ALL_CONTROL_IDS.len()] {
    let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
    [
        (
            ID_MESSAGE,
            s(MARGIN_H, dpi),
            s(MESSAGE_Y, dpi),
            s(CONTENT_W, dpi),
            s(MESSAGE_H, dpi),
        ),
        (
            ID_BTN_EXECUTE_NOW,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            s(BUTTON_W, dpi),
            s(BUTTON_H, dpi),
        ),
        (
            ID_BTN_CANCEL,
            btn_xs[1],
            s(BUTTON_Y, dpi),
            s(BUTTON_W, dpi),
            s(BUTTON_H, dpi),
        ),
    ]
}

thread_local! {
    /// 開いているカウントダウンの `HWND`（無ければ 0）。窓が `WM_CREATE` で入れ、
    /// `WM_DESTROY` で消す（`job_list_dialog` と同じ持ち方）。
    static ACTIVE: Cell<isize> = const { Cell::new(0) };
}

/// 開いているカウントダウンがあればその `HWND`。
pub fn active() -> Option<HWND> {
    let raw = ACTIVE.with(|a| a.get());
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut _);
    // SAFETY: 本モジュールが作った窓。破棄済みかは OS にも確かめる。
    unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
}

/// メッセージループの前処理（`ui_thread` から呼ぶ）。`Tab` と `Esc` を効かせる。
/// 宛先がこの窓とその子のときだけ通す（`job_list_dialog::pretranslate` と同じ）。
pub fn pretranslate(message: &MSG) -> bool {
    let Some(window) = active() else {
        return false;
    };
    let target = message.hwnd;
    // SAFETY: どちらも有効なウィンドウハンドル。
    let mine = target == window || unsafe { IsChild(window, target) }.as_bool();
    // SAFETY: `window` は生存を確かめた自前の窓。
    mine && unsafe { IsDialogMessageW(window, message) }.as_bool()
}

/// 窓を壊す。
///
/// **`DialogHelper::restore_parent_and_close` を使わない。** あちらは親を無効化していた
/// モーダル用で、`modal_parent` の台帳に押さえ手が居なければ親を有効へ戻す。この窓は親を
/// 無効化しておらず、しかも**別のモーダル（システムの `MessageBox` など台帳に載らないもの）が
/// 主窓を無効化している最中に**閉じられうる——そこで有効へ戻すと、答えを待っている画面の
/// 裏で主窓が動き出す。
fn close_window(window: HWND) {
    // SAFETY: 自前の窓。`WM_DESTROY` は `dialog_wnd_proc` が借用の外で後始末する。
    unsafe {
        let _ = DestroyWindow(window);
    }
}

/// 操作の表示名（進捗ダイアログのコンボと同じ語）。
pub fn action_label(action: FinishAction) -> String {
    match action {
        FinishAction::None => crate::fl!("finish-action-none"),
        FinishAction::Sleep => crate::fl!("finish-action-sleep"),
        FinishAction::Hibernate => crate::fl!("finish-action-hibernate"),
        FinishAction::Shutdown => crate::fl!("finish-action-shutdown"),
    }
}

/// 本文。止まっている間は理由を添える。
fn message_text(action: FinishAction, remaining: u32, paused: bool) -> String {
    let action = action_label(action);
    if paused {
        crate::fl!(
            "finish-action-countdown-paused",
            action = action,
            seconds = remaining
        )
    } else {
        crate::fl!(
            "finish-action-countdown",
            action = action,
            seconds = remaining
        )
    }
}

struct DialogState {
    action: FinishAction,
    remaining: u32,
    paused: bool,
    /// 失敗を知らせる投函先（主ウィンドウ）。
    owner: HWND,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    /// 窓が自分で閉じた（取り消し・実行・中断）か。立っていないまま `on_destroy` へ来たら、
    /// 所有窓ごと壊された＝取り消しとして扱う（モジュールコメント）。
    closed_on_purpose: bool,
    /// 数え始めた時点の台帳の世代（[`finish_action::generation`]）。見直しの時点で変わって
    /// いれば、その 1 秒の間にジョブが走った（始まって終わった短いジョブを含む）。
    generation: u64,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let layout = control_layout(dpi);
        ControlBuilder::new(window, dpi)
            .text(&message_text(self.action, self.remaining, self.paused))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[0].1, layout[0].2, layout[0].3, layout[0].4)
            .id(ID_MESSAGE)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("finish-action-execute-now"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[1].1, layout[1].2, layout[1].3, layout[1].4)
            .id(ID_BTN_EXECUTE_NOW)
            .build()?;
        // 既定ボタンは取り消し側。`Enter` で誤って電源を落とさないため。
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        BS_DEFPUSHBUTTON as u32,
                    ),
            )
            .group_member(GroupMember::Button)
            .rect_raw(layout[2].1, layout[2].2, layout[2].3, layout[2].4)
            .id(ID_BTN_CANCEL)
            .build()?;
        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    fn update_message(&self, window: HWND) {
        // SAFETY: 自前の子コントロール。
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_MESSAGE) {
                let _ = SetWindowTextW(
                    ctrl,
                    &HSTRING::from(message_text(self.action, self.remaining, self.paused)),
                );
            }
        }
    }

    /// 自分の意思で閉じる。`on_destroy` が取り消しと取り違えないよう、先に印を立てる。
    fn close(&mut self, window: HWND) {
        self.closed_on_purpose = true;
        close_window(window);
    }

    /// 予約を外して閉じる（取り消し）。
    fn cancel(&mut self, window: HWND) {
        finish_action::set_reservation(FinishAction::None);
        log::info!("finish action: cancelled from countdown");
        self.close(window);
    }

    /// 予約を外し、窓を閉じてから実行する。
    ///
    /// **閉じてから実行する**——シャットダウンは要求を受け付けて戻るが、スリープは復帰する
    /// まで戻らない。先に実行すると、復帰した画面にカウントダウンが残る。
    fn execute(&mut self, window: HWND) {
        let action = self.action;
        let owner = self.owner;
        finish_action::set_reservation(FinishAction::None);
        self.close(window);
        if let Err(e) = crate::infrastructure::power::execute(action) {
            log::error!("finish action: {action:?} failed: {e}");
            post_app_message(
                owner,
                AppMessage::FinishActionNotice {
                    message: crate::fl!(
                        "finish-action-failed",
                        action = action_label(action),
                        detail = e.message()
                    ),
                },
            );
        }
    }

    /// 残り `remaining` 秒からの判定（[`finish_action::tick_decision`]）。材料をここ 1 か所で
    /// 揃える——1 秒ごとの見直しと［今すぐ実行］が同じ条件で判定するため。
    fn decide(&self, remaining: u32) -> Tick {
        finish_action::tick_decision(
            remaining,
            finish_action::reservation() == self.action,
            finish_action::all_idle() && finish_action::generation() == self.generation,
            finish_action::any_main_window_disabled(),
        )
    }

    /// ［今すぐ実行］。**見直しと同じ条件を通してから実行する**（PR#2665 レビュー P1）。
    ///
    /// ジョブの再開による中断は 1 秒ごとの見直しまで遅れるので、無条件に実行すると、別の窓で
    /// 始めたコピーの書き込み中や、予約を取り消した直後でも電源を落とせてしまう。条件が崩れて
    /// いれば実行しない——ジョブが走った・予約が変わったなら閉じて待ちへ戻り（見直しの中断と
    /// 同じ）、判断待ちのモーダルがあるなら何もしない。
    fn execute_now(&mut self, window: HWND) {
        match self.decide(1) {
            Tick::Execute => self.execute(window),
            Tick::Abort => {
                log::info!("finish action: run-now refused (jobs resumed or reservation changed)");
                self.close(window);
            }
            Tick::Pause | Tick::Continue(_) => {
                log::info!("finish action: run-now refused while a modal is open");
            }
        }
    }

    fn on_tick(&mut self, window: HWND) {
        let decision = self.decide(self.remaining);
        match decision {
            Tick::Abort => {
                log::info!(
                    "finish action: countdown aborted (jobs resumed or reservation changed)"
                );
                self.close(window);
            }
            Tick::Pause => {
                if !self.paused {
                    self.paused = true;
                    self.update_message(window);
                }
            }
            Tick::Continue(left) => {
                self.remaining = left;
                self.paused = false;
                self.update_message(window);
            }
            Tick::Execute => self.execute(window),
        }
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
        ACTIVE.with(|a| a.set(window.0 as isize));
        // SAFETY: 自分自身へタイマーを張る。`WM_DESTROY` で必ず落とす。
        unsafe {
            let _ = SetTimer(Some(window), TICK_TIMER_ID, TICK_INTERVAL_MS, None);
        }
        log::info!(
            "finish action: countdown started ({:?}, {}s)",
            self.action,
            self.remaining
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_BTN_EXECUTE_NOW => self.execute_now(window),
            // `Esc`（`IDCANCEL`）も取り消し。`Enter`（`IDOK`）は既定ボタン＝取り消しへ落とす。
            ID_BTN_CANCEL | id::ID_OK => self.cancel(window),
            _ => {}
        }
        LRESULT(0)
    }

    /// 閉じるボタン（×）も取り消し。黙って閉じて予約だけ残すと、次に全窓が落ち着いた
    /// ときに思いがけず実行される。
    fn on_close(&mut self, window: HWND) -> LRESULT {
        self.cancel(window);
        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            self.h_font = new_font;
            if let Some(old) = self.owned_font.replace(new_font) {
                // SAFETY: 自分で作って自分だけが持っていたフォント。
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        // SAFETY: 窓を OS の推奨矩形へ移し、子を新しい尺で置き直す。帯の塗り直しのため
        // 最後に窓ぜんぶを無効化する（`job_list_dialog::on_dpi_changed` の doc）。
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
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        // SAFETY: `on_create` で張ったタイマーを落とす。
        unsafe {
            let _ = KillTimer(Some(window), TICK_TIMER_ID);
        }
        if let Some(font) = self.owned_font.take() {
            // SAFETY: `on_dpi_changed` が作った自前のフォント。
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        ACTIVE.with(|a| a.set(0));
        if !self.closed_on_purpose {
            log::info!("finish action: countdown destroyed with its owner; reservation cancelled");
            finish_action::set_reservation(FinishAction::None);
            // 利用者から見ると「窓を閉じた」と「電源操作をやめた」は別の操作なので、残っている
            // 窓で知らせる（所有窓はこの直後に壊れる）。
            finish_action::notify_other_window(
                self.owner,
                crate::fl!(
                    "finish-action-cancelled-window-closed",
                    action = action_label(self.action)
                ),
            );
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_TIMER if wparam.0 == TICK_TIMER_ID => {
                self.on_tick(window);
                Some(LRESULT(0))
            }
            // 開いている間にジョブが走って終わった（[`open`]）。全窓が落ち着いた時点から
            // 数え直す——「全ジョブ完了から 60 秒」を守る。
            WM_FINISH_RESTART => {
                // 操作も最新へ差し替える（PR#2665 レビュー P2）。開いている間に予約を変えて
                // からジョブが終わると、ここへ来る。古い操作のままだと次の見直しで予約と
                // 食い違って閉じ、全窓は既に落ち着いているので見直しは二度と投函されない。
                if let Some(action) = FinishAction::from_index(wparam.0) {
                    self.action = action;
                }
                self.remaining = COUNTDOWN_SECONDS;
                self.generation = finish_action::generation();
                self.paused = false;
                self.update_message(window);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// カウントダウンを開く（**モードレス**、最前面）。
///
/// 既に開いていれば、新しく作らずに**最新の操作で数え直させて**前面へ出す。開いている窓へ見直しが
/// 届くのは、開いている間にジョブが走って終わったときだけ（台帳が落ち着いた遷移でしか
/// 投函しない）で、そのときは落ち着いた時点から 60 秒を数え直すのが仕様。
pub fn open(owner: HWND, action: FinishAction, h_font: HFONT) {
    if let Some(existing) = active() {
        // SAFETY: 生存を確かめた自前の窓。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                existing,
                WM_FINISH_RESTART,
                Some(WPARAM(action.index())),
                None,
            );
            let _ = SetForegroundWindow(existing);
        }
        return;
    }

    // SAFETY: `owner` は有効なウィンドウ。0 は取得失敗（既定の 96 へ倒す）。
    let dpi = unsafe { GetDpiForWindow(owner) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        action,
        remaining: COUNTDOWN_SECONDS,
        paused: false,
        owner,
        h_font,
        owned_font: None,
        dpi,
        closed_on_purpose: false,
        generation: finish_action::generation(),
    }));
    // 作成失敗時に所有権の行方を見分ける見張り（`job_list_dialog::open` と同じ）。
    let ownership = Rc::downgrade(&state);
    let state_ptr = Rc::into_raw(state);

    if let Err(e) = DialogHelper::register_and_create_window(WindowCreateParams {
        parent: owner,
        class_name: w!("NextFilerFinishActionWindow"),
        title: &crate::fl!("finish-action-countdown-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        // 他のアプリの窓の下に隠れないよう最前面へ置く（無人のつもりで離れた利用者が戻って
        // きたとき、取り消せる窓が隠れていない）。**主窓を最小化すると、所有される窓として
        // 一緒に隠れる**（`WS_EX_TOPMOST` は Z 順を変えるだけ）。その間もカウントダウンは進む。
        ex_style: WINDOW_EX_STYLE::default() | WS_EX_TOPMOST,
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    }) {
        log::error!("完了時アクションのカウントダウンを作成できませんでした: {e}");
        if ownership.strong_count() > 0 {
            // SAFETY: 強参照が残っている＝誰にも回収されていない。1 度だけ戻す。
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_is_both_fonted_and_relaid_out() {
        for dpi in [96u32, 144] {
            let mut laid: Vec<i32> = control_layout(dpi).iter().map(|e| e.0).collect();
            laid.sort_unstable();
            let mut all = ALL_CONTROL_IDS.to_vec();
            all.sort_unstable();
            assert_eq!(laid, all);
        }
    }

    #[test]
    fn message_names_the_action_and_seconds() {
        crate::tests::i18n::init_i18n();
        let text = message_text(FinishAction::Shutdown, 42, false);
        assert!(text.contains("42"), "{text}");
        assert!(
            text.contains(&action_label(FinishAction::Shutdown)),
            "{text}"
        );
        let paused = message_text(FinishAction::Shutdown, 42, true);
        assert_ne!(text, paused, "止まっている間は理由を添える");
    }

    /// シャットダウンを予約してカウントダウンを開く。所有窓は持たせない（親無しでも
    /// `register_and_create_window` は窓を作る。進捗ダイアログのテストと同じ）。
    fn open_with_shutdown() -> HWND {
        finish_action::reset_for_test();
        finish_action::set_reservation(FinishAction::Shutdown);
        open(HWND::default(), FinishAction::Shutdown, HFONT::default());
        active().expect("カウントダウンが開いていない")
    }

    fn send(window: HWND, message: u32, wparam: usize) {
        // SAFETY: 生存中の自前の窓へ同期で送る。
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                window,
                message,
                Some(WPARAM(wparam)),
                Some(LPARAM(0)),
            );
        }
    }

    /// **取り消しの入口（［キャンセル］= `Esc`・`Enter`・×）はどれも予約を外して閉じること。**
    ///
    /// どれかが閉じるだけで予約を残すと、次に全窓が落ち着いたときに思いがけず電源が落ちる。
    /// `Enter` が実行側へ寄ると、目の前の利用者が誤って電源を落とす。
    #[test]
    fn every_way_to_dismiss_the_countdown_cancels_the_reservation() {
        use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_COMMAND};

        for (how, message, wparam) in [
            ("［キャンセル］/ Esc", WM_COMMAND, ID_BTN_CANCEL as usize),
            ("Enter", WM_COMMAND, id::ID_OK as usize),
            ("×", WM_CLOSE, 0),
        ] {
            let window = open_with_shutdown();
            send(window, message, wparam);
            assert!(active().is_none(), "{how}: 窓が閉じていない");
            assert_eq!(
                finish_action::reservation(),
                FinishAction::None,
                "{how}: 予約が残っている"
            );
        }
        finish_action::reset_for_test();
    }

    /// **所有窓ごと壊されたら、取り消しとして予約を外すこと。**
    ///
    /// 主窓を閉じるとこの窓も壊れるが、そのとき通るのは `on_destroy` だけ。予約が残ると、
    /// どのコンボにも出ないまま後日のコピーの完了でカウントダウンが出る。
    #[test]
    fn destroying_the_countdown_from_outside_cancels_the_reservation() {
        let window = open_with_shutdown();
        // 親無しで開くので、可視なら CI 中に画面左上へ出る（#2682。最前面を落とすことは
        // `dialog_helper` 側のテストが縛る）。
        // SAFETY: 生存中の自前の窓を問い合わせるだけ。
        let visible =
            unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }.as_bool();
        assert!(!visible, "テストで開いたカウントダウンが画面に出ている");
        // SAFETY: 自前の窓を外から壊す（所有窓の破棄と同じく `on_destroy` だけが走る）。
        unsafe {
            let _ = DestroyWindow(window);
        }
        assert!(active().is_none());
        assert_eq!(finish_action::reservation(), FinishAction::None);
        finish_action::reset_for_test();
    }

    /// **ジョブが再び走り出したら、窓は閉じても予約は残すこと。**
    ///
    /// 予約まで外すと、カウントダウン中に次のコピーを始めた利用者の予約が黙って消え、
    /// 夜間に電源が落ちない。
    #[test]
    fn a_tick_while_jobs_are_running_closes_the_window_but_keeps_the_reservation() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1463 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert!(active().is_none(), "ジョブが走っているのに窓が残っている");
        assert_eq!(
            finish_action::reservation(),
            FinishAction::Shutdown,
            "中断で予約が外れた"
        );
        finish_action::reset_for_test();
    }

    /// **1 秒の見直しの間に始まって終わった短いジョブも「走った」と数えること。**
    ///
    /// 見直しの時点では落ち着いて見えるので、状態だけを見ると残り 1 秒のまま実行へ進み、
    /// 「全ジョブ完了から 60 秒」が崩れる。
    #[test]
    fn a_job_that_started_and_finished_between_ticks_aborts_the_countdown() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1465 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);
        state.ui.processing_tasks_count = 0;
        finish_action::sync_window(&state);
        assert!(
            finish_action::all_idle(),
            "前提: 見直しの時点では落ち着いて見える"
        );

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert!(active().is_none(), "間に走ったジョブを見逃した");
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        finish_action::reset_for_test();
    }

    /// **開いている窓へもう一度開く要求が来たら、60 秒から数え直すこと。**
    #[test]
    fn reopening_restarts_the_countdown() {
        crate::tests::i18n::init_i18n();
        let window = open_with_shutdown();
        send(window, WM_TIMER, TICK_TIMER_ID);
        send(window, WM_TIMER, TICK_TIMER_ID);
        let text_of = |w: HWND| {
            // SAFETY: 生存中の自前の窓の子。
            let ctrl = unsafe { GetDlgItem(Some(w), ID_MESSAGE) }.expect("本文が無い");
            let mut buf = [0u16; 512];
            let n =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(ctrl, &mut buf) };
            String::from_utf16_lossy(&buf[..n as usize])
        };
        assert!(text_of(window).contains("58"), "{}", text_of(window));

        open(HWND::default(), FinishAction::Shutdown, HFONT::default());
        assert_eq!(active(), Some(window), "2 枚目を作った");
        assert!(text_of(window).contains("60"), "{}", text_of(window));
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }

    /// **［今すぐ実行］も見直しと同じ条件を通すこと**（PR#2665 レビュー P1）。
    ///
    /// ジョブが再び走っているのに押されたら、実行せずに閉じて待ちへ戻る（予約は残す）。
    /// 実行へ進むと予約は「何もしない」へ戻るので、予約が残っていることで実行していないと分かる。
    #[test]
    fn run_now_is_refused_while_jobs_are_running() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let window = open_with_shutdown();
        let mut state = create_test_state();
        state.ui.main_window = Some(HWND(0x1468 as *mut _));
        state.ui.processing_tasks_count = 1;
        finish_action::sync_window(&state);

        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_EXECUTE_NOW as usize,
        );
        assert!(active().is_none(), "ジョブが走っているのに窓が残っている");
        assert_eq!(
            finish_action::reservation(),
            FinishAction::Shutdown,
            "ジョブが走っているのに実行へ進んだ"
        );
        finish_action::reset_for_test();
    }

    /// **予約を変えたあとに使い回された窓は、新しい操作で数え直すこと**（PR#2665 レビュー P2）。
    ///
    /// 古い操作のままだと次の見直しで予約と食い違って閉じ、全窓は既に落ち着いているので
    /// 見直しは二度と来ない——予約が残ったまま発火しない。
    #[test]
    fn reopening_with_a_changed_reservation_switches_the_action() {
        let window = open_with_shutdown();
        finish_action::set_reservation(FinishAction::Sleep);
        open(HWND::default(), FinishAction::Sleep, HFONT::default());
        assert_eq!(active(), Some(window), "2 枚目を作った");

        send(window, WM_TIMER, TICK_TIMER_ID);
        assert_eq!(
            active(),
            Some(window),
            "操作が古いまま予約と食い違って閉じた"
        );
        assert_eq!(finish_action::reservation(), FinishAction::Sleep);
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }

    /// **落ち着いたままなら 1 秒ぶん進めるだけで、窓も予約もそのまま。**（上の対照。
    /// `on_tick` が材料を取り違えて常に閉じる退行を拾う）
    #[test]
    fn a_tick_while_idle_counts_down_without_closing() {
        let window = open_with_shutdown();
        send(window, WM_TIMER, TICK_TIMER_ID);
        assert_eq!(active(), Some(window));
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        send(
            window,
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            ID_BTN_CANCEL as usize,
        );
        finish_action::reset_for_test();
    }
}
