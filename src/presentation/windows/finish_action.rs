//! ジョブ完了時アクションの予約と、プロセス全体の「処理中」の台帳（#1460）。
//!
//! 進捗ダイアログのコンボで電源操作（スリープ / 休止 / シャットダウン）を予約すると、
//! **プロセス内の全窓で汎用経路のジョブが 1 本も無くなった**ときにカウントダウン
//! （`finish_action_countdown_dialog`）が出て、取り消されなければ実行する。
//!
//! # なぜプロセス単位か
//!
//! `JobManager` と `processing_tasks_count` は**窓ごと**にある（#798）。窓 1 枚の数だけを
//! 見ると、別の窓でコピーが走っている最中にシャットダウンする。そこで各窓が自分の
//! 「処理中か」をこの台帳へ書き、判定は台帳の全体で行う。窓どうしの `WindowState` を
//! 覗き合わない（別の窓がモーダルループの中で `&mut` を握っていることがある）。
//!
//! # 「処理中」の中身
//!
//! - 汎用経路のジョブ（`processing_tasks_count > 0`）。増減は投入の合流点
//!   `record_job_submission` と完了の合流点 `handle_file_op_complete` の 1 か所ずつで、
//!   どちらも直後に [`sync_window`] を呼ぶ。`Dedicated` 経路（一覧の取得など）は数えない
//!   ——同じ線引きで `processing_tasks_count` も数えていない。
//! - 内蔵コマンドの列（#1536、`command_sequence`）。ジョブの完了から次のステップの投入までの
//!   間は件数が 0 になるので、列そのものを処理中とみなす。
//!
//! 窓が壊れたら台帳から外す（[`forget_window`]）。ただし**処理中のまま壊れた窓は「落ち着いた」に
//! 数えない**。窓を閉じても `JobManager` は走っているジョブを止めない（`Drop` を持たず、
//! ワーカーのスレッドはそのまま書き続ける）のに、完了通知は壊れた窓へ届かず誰も数を減らさない。
//! 外したとたんに落ち着いた扱いにすると、残ったジョブの書き込み中に電源を落とす。終わりを
//! 数える手段が無いので、そうした窓は孤児として数え続け、このプロセスでは予約を発火させない
//! （安全側。最後の窓が閉じればプロセスごと終わる）。
//!
//! # 注意喚起（#2669）も同じ台帳から
//!
//! 窓ごとの「処理中→落ち着いた」遷移で [`AppMessage::RequestAttention`] を投函する
//! （[`attention`](crate::presentation::windows::attention)）。予約と違って全窓を待たない。
//!
//! # 予約は 1 回きり
//!
//! 実行・取り消しのどちらでも「何もしない」へ戻す。config には書かない。

use std::cell::RefCell;
use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_ERR, CB_GETCOUNT, CB_GETCURSEL, CB_GETITEMDATA, CB_SETCURSEL, CB_SETITEMDATA,
    IsWindow, SendMessageW,
};
use windows::core::HSTRING;

use crate::domain::finish_action::FinishAction;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::window_state::WindowState;

/// カウントダウンの秒数。
pub const COUNTDOWN_SECONDS: u32 = 60;

/// Win32 非依存の台帳本体。
#[derive(Debug, Default)]
pub struct Ledger {
    /// 処理中の窓（ハンドル値）。
    busy: HashSet<isize>,
    /// 処理中のまま壊れた窓の数（モジュールコメント）。ハンドル値の集合に残さず数で持つ——
    /// 壊れた窓のハンドル値は新しい窓に再利用されうるので、集合に残すとその窓の書き込みで
    /// 消えてしまう。
    orphaned: usize,
    /// 窓が処理中へ入った回数（減らない）。カウントダウンは開いた時点の値を控え、変わって
    /// いたら「その間にジョブが走った」とみなす——1 秒の見直しの間に始まって終わる短い
    /// ジョブ（リネーム等）は、見直しの時点では落ち着いて見えるため、状態だけでは拾えない。
    generation: u64,
    reservation: FinishAction,
}

impl Ledger {
    /// 窓の「処理中」を書き、**この書き込みで全窓が落ち着いた**かを返す。
    pub fn set_busy(&mut self, window: isize, busy: bool) -> bool {
        let was_idle = self.all_idle();
        if busy {
            if self.busy.insert(window) {
                self.generation += 1;
            }
        } else {
            self.busy.remove(&window);
        }
        !was_idle && self.all_idle()
    }

    /// 壊れる窓を台帳から外す。処理中だった窓は孤児として数え、`true` を返す。
    ///
    /// **この呼び出しで落ち着いた状態へ遷移することは無い**——処理中でなかった窓を外しても
    /// 全体は変わらず、処理中だった窓は孤児として残る。
    pub fn forget(&mut self, window: isize) -> bool {
        let orphaned = self.busy.remove(&window);
        if orphaned {
            self.orphaned += 1;
        }
        orphaned
    }

    /// この窓が処理中か。
    pub fn is_busy(&self, window: isize) -> bool {
        self.busy.contains(&window)
    }

    /// 窓の「処理中」を書き、遷移を返す。`window_settled` は**この窓が**処理中から落ち着いた
    /// 書き込みだけで真（注意喚起, #2669）——落ち着いたままの書き直し（列の進行・再列挙のたびに
    /// 呼ばれる）では鳴らさない。`all_settled` は [`set_busy`](Self::set_busy) の戻り値と同じ。
    pub fn transition(&mut self, window: isize, busy: bool) -> BusyTransition {
        let was_busy = self.is_busy(window);
        let all_settled = self.set_busy(window, busy);
        BusyTransition {
            window_settled: was_busy && !busy,
            all_settled,
        }
    }

    /// 全窓が落ち着いていて、孤児になったジョブも無いか。
    pub fn all_idle(&self) -> bool {
        self.busy.is_empty() && self.orphaned == 0
    }

    /// 処理中のまま壊れた窓があったか（このプロセスでは予約が発火しない）。
    pub fn has_orphans(&self) -> bool {
        self.orphaned > 0
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn reservation(&self) -> FinishAction {
        self.reservation
    }

    pub fn set_reservation(&mut self, action: FinishAction) {
        self.reservation = action;
    }
}

/// [`Ledger::transition`] の結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusyTransition {
    /// この窓が処理中から落ち着いた。
    pub window_settled: bool,
    /// この書き込みで全窓が落ち着いた。
    pub all_settled: bool,
}

thread_local! {
    /// UI スレッドの台帳。全窓が同じ UI スレッドに乗る（#798）。
    static LEDGER: RefCell<Ledger> = RefCell::new(Ledger::default());
    /// 予約を映すコンボ（進捗ダイアログの「完了時」）のハンドル値。予約が変わったら全部へ
    /// 映す——どのダイアログで変えても、他のダイアログの表示が古いまま残らないように。
    static COMBOS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

fn with<R>(f: impl FnOnce(&mut Ledger) -> R) -> R {
    LEDGER.with(|l| f(&mut l.borrow_mut()))
}

/// いまの予約。
pub fn reservation() -> FinishAction {
    with(|l| l.reservation())
}

/// 全窓が落ち着いているか。
pub fn all_idle() -> bool {
    with(|l| l.all_idle())
}

/// 処理中のまま壊れた窓があったか（[`Ledger::has_orphans`]）。
pub fn has_orphans() -> bool {
    with(|l| l.has_orphans())
}

/// 窓が処理中へ入った回数（[`Ledger::generation`]）。
pub fn generation() -> u64 {
    with(|l| l.generation())
}

/// 残っている主窓のどれか（`except` 以外）へトーストを投函する。予約を取り消したことを、
/// 取り消しの原因になった窓が消えていても知らせるため。
pub fn notify_other_window(except: HWND, message: String) {
    if let Some(target) = crate::presentation::windows::window_registry::all()
        .into_iter()
        .find(|w| *w != except)
    {
        post_app_message(target, AppMessage::FinishActionNotice { message });
    }
}

/// 予約を変え、登録済みのコンボすべてへ映す（`CB_SETCURSEL` は `CBN_SELCHANGE` を起こさない
/// ので、映した先から再び予約が書かれることはない）。
pub fn set_reservation(action: FinishAction) {
    with(|l| l.set_reservation(action));
    log::info!("finish action: reservation = {action:?}");
    let combos = COMBOS.with(|c| c.borrow().clone());
    for raw in combos {
        let combo = HWND(raw as *mut _);
        // SAFETY: 登録時に作った子コントロール。破棄済みかは `IsWindow` で確かめる。
        if unsafe { IsWindow(Some(combo)) }.as_bool() {
            select_in_combo(combo, action);
        }
    }
}

/// コンボへ選択肢を詰め、いまの予約を選ぶ。
///
/// **この機で使えない操作は載せない**（休止ファイルの無い機の「休止状態」など）。コンボの
/// 項目は個別に無効化できないので、載せると選べてしまい、0 秒の時点で失敗する。そのため
/// 項目の位置と [`FinishAction::ALL`] の位置は一致しない——項目には `ALL` での位置を
/// アイテムデータとして持たせ、読み書きはそれで行う。
pub fn fill_combo(combo: HWND, label: impl Fn(FinishAction) -> String) {
    for action in FinishAction::ALL {
        if !crate::infrastructure::power::is_available(action) {
            continue;
        }
        // SAFETY: 呼び出し側が作ったコンボ。文字列は呼び出しの間だけ有効。
        unsafe {
            let text = HSTRING::from(label(action));
            let index = SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(text.as_ptr() as isize)),
            )
            .0;
            if index >= 0 {
                SendMessageW(
                    combo,
                    CB_SETITEMDATA,
                    Some(WPARAM(index as usize)),
                    Some(LPARAM(action.index() as isize)),
                );
            }
        }
    }
    select_in_combo(combo, reservation());
}

/// コンボで `action` の項目を選ぶ。載っていなければ何も選ばない。
pub fn select_in_combo(combo: HWND, action: FinishAction) {
    // SAFETY: 生存中のコンボへの問い合わせと選択。
    unsafe {
        let count = SendMessageW(combo, CB_GETCOUNT, None, None).0;
        let position = (0..count.max(0)).find(|&i| {
            SendMessageW(combo, CB_GETITEMDATA, Some(WPARAM(i as usize)), None).0
                == action.index() as isize
        });
        let target = position.map_or(usize::MAX, |i| i as usize);
        SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(target)), Some(LPARAM(0)));
    }
}

/// コンボでいま選ばれている操作。
pub fn combo_selection(combo: HWND) -> Option<FinishAction> {
    // SAFETY: 生存中のコンボへの問い合わせ。
    unsafe {
        let index = SendMessageW(combo, CB_GETCURSEL, None, None).0;
        if index == CB_ERR as isize {
            return None;
        }
        let data = SendMessageW(combo, CB_GETITEMDATA, Some(WPARAM(index as usize)), None).0;
        FinishAction::from_index(usize::try_from(data).ok()?)
    }
}

/// 予約を映すコンボを登録する（進捗ダイアログの `on_create`）。
pub fn register_combo(combo: HWND) {
    COMBOS.with(|c| c.borrow_mut().push(combo.0 as isize));
}

/// コンボの登録を外す（進捗ダイアログの `on_destroy`）。
pub fn unregister_combo(combo: HWND) {
    COMBOS.with(|c| c.borrow_mut().retain(|raw| *raw != combo.0 as isize));
}

/// 窓の「処理中」を `WindowState` から読み直して台帳へ書く。
///
/// この書き込みで全窓が落ち着き、予約があれば、この窓へ [`AppMessage::CheckFinishAction`]
/// を投函する。**その場でカウントダウンを出さない**——ここは完了処理や列の判定の途中で、
/// その残り（次のステップの投入・再列挙）より先に判定を確定させないため。投函先で
/// もう一度確かめる。
pub fn sync_window(state: &WindowState) {
    let Some(window) = state.ui.main_window else {
        return;
    };
    let busy = state.ui.processing_tasks_count > 0 || state.ui.command_sequence.is_some();
    let BusyTransition {
        window_settled,
        all_settled,
    } = with(|l| l.transition(window.0 as isize, busy));
    if all_settled && reservation().is_reserved() {
        post_app_message(window, AppMessage::CheckFinishAction);
    }
    // 注意喚起（#2669）は**この窓の**遷移で鳴らす（全窓ではない——別の窓が処理中でも、この窓の
    // 完了は知らせる）。予約と同じく投函し、配送先で「まだ落ち着いているか」を確かめ直す。
    if window_settled {
        post_app_message(
            window,
            AppMessage::RequestAttention(
                crate::presentation::windows::attention::AttentionReason::Settled,
            ),
        );
    }
}

/// 窓が処理中か（注意喚起の配送先での確かめ直し, #2669）。
pub fn window_busy(window: HWND) -> bool {
    with(|l| l.is_busy(window.0 as isize))
}

/// 壊れる窓を台帳から外す（`WM_DESTROY`）。処理中のまま壊れた窓は孤児として残す
/// （[`Ledger::forget`]）ので、ここから見直しを投函することは無い。
///
/// 孤児が出たら、このプロセスでは予約が発火しない。**予約を外して全コンボの表示を事実に
/// 合わせ、残っている窓へ知らせる**——表示だけ「シャットダウン」のまま残すと、利用者は
/// 予約が生きていると信じて離席する。
pub fn forget_window(window: HWND) {
    if !with(|l| l.forget(window.0 as isize)) {
        return;
    }
    log::warn!(
        "finish action: a window closed while its jobs were running; \
         the finish action will not run in this process"
    );
    if reservation().is_reserved() {
        set_reservation(FinishAction::None);
        notify_other_window(window, crate::fl!("finish-action-orphaned"));
    }
}

/// どれかの主窓がモーダルで無効化されているか。
///
/// 利用者の判断を待つ画面（エラー・転送レポート・同期のプレビュー等）は owner の主窓を
/// 無効化する。その間はカウントダウンを進めない（推奨 B）。
pub fn any_main_window_disabled() -> bool {
    crate::presentation::windows::window_registry::all()
        .into_iter()
        // SAFETY: 台帳の窓は生存中の主窓。
        .any(|w| unsafe { !IsWindowEnabled(w).as_bool() })
}

/// カウントダウンの 1 秒ごとの判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// 予約が外れた、またはジョブが再び走り出した。窓を閉じて待ちへ戻る（予約は残す）。
    Abort,
    /// モーダルが開いている。秒数を進めない。
    Pause,
    /// 1 秒進めた。残り秒数。
    Continue(u32),
    /// 0 に達した。実行する。
    Execute,
}

/// `remaining` 秒が残っている状態で 1 秒経ったときの判定（純関数）。
///
/// 見る順は「止める理由 → 待つ理由 → 進める」。ジョブが走り出したのにモーダルがあるからと
/// 待ち続けると、ジョブが終わる前にモーダルが閉じた瞬間に実行へ進みうる。
pub fn tick_decision(remaining: u32, reserved: bool, idle: bool, modal_open: bool) -> Tick {
    if !reserved || !idle {
        return Tick::Abort;
    }
    if modal_open {
        return Tick::Pause;
    }
    match remaining.saturating_sub(1) {
        0 => Tick::Execute,
        left => Tick::Continue(left),
    }
}

#[cfg(test)]
pub(crate) fn registered_combo_count() -> usize {
    COMBOS.with(|c| c.borrow().len())
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    with(|l| *l = Ledger::default());
    COMBOS.with(|c| c.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_requires_every_window() {
        let mut ledger = Ledger::default();
        assert!(!ledger.set_busy(1, true));
        assert!(!ledger.set_busy(2, true));
        assert!(!ledger.set_busy(1, false), "窓 2 がまだ処理中");
        assert!(!ledger.all_idle());
        assert!(ledger.set_busy(2, false), "最後の窓が落ち着いた");
        assert!(ledger.all_idle());
    }

    #[test]
    fn staying_idle_is_not_a_transition() {
        let mut ledger = Ledger::default();
        assert!(
            !ledger.set_busy(1, false),
            "最初から落ち着いている窓は遷移しない"
        );
        ledger.set_busy(1, true);
        assert!(ledger.set_busy(1, false));
        assert!(!ledger.set_busy(1, false), "2 度目の書き込みは遷移しない");
    }

    /// 注意喚起（#2669）は窓ごとに判定する。別の窓が処理中でも、この窓の遷移は報告する。
    #[test]
    fn a_window_settles_while_another_is_busy() {
        let mut ledger = Ledger::default();
        ledger.transition(1, true);
        ledger.transition(2, true);
        assert_eq!(
            ledger.transition(1, false),
            BusyTransition {
                window_settled: true,
                all_settled: false
            },
            "窓 2 が処理中でも窓 1 の遷移は報告する"
        );
        assert_eq!(
            ledger.transition(2, false),
            BusyTransition {
                window_settled: true,
                all_settled: true
            }
        );
    }

    /// 遷移でない書き込み（落ち着いたまま・処理中のまま・処理中へ入る）では鳴らさない。
    /// `sync_window` は列の進行や再列挙のたびに呼ばれるので、ここが崩れると点滅が繰り返される。
    #[test]
    fn only_busy_to_idle_settles_a_window() {
        let mut ledger = Ledger::default();
        assert!(
            !ledger.transition(1, false).window_settled,
            "最初から落ち着いている"
        );
        assert!(!ledger.transition(1, true).window_settled, "処理中へ入る");
        assert!(!ledger.transition(1, true).window_settled, "処理中のまま");
        assert!(
            ledger.transition(1, false).window_settled,
            "処理中→落ち着いた"
        );
        assert!(
            !ledger.transition(1, false).window_settled,
            "落ち着いたままの書き直し"
        );
    }

    #[test]
    fn entering_busy_advances_the_generation_once() {
        let mut ledger = Ledger::default();
        let start = ledger.generation();
        ledger.set_busy(1, true);
        ledger.set_busy(1, true);
        assert_eq!(
            ledger.generation(),
            start + 1,
            "処理中のままの書き直しは数えない"
        );
        ledger.set_busy(1, false);
        assert_eq!(ledger.generation(), start + 1, "落ち着く側は数えない");
        ledger.set_busy(1, true);
        assert_eq!(ledger.generation(), start + 2);
    }

    /// 孤児が出たら予約を外し、全コンボの表示を事実に合わせる（表示だけ残すと、利用者は
    /// 予約が生きていると信じて離席する）。
    #[test]
    fn orphaning_a_window_withdraws_the_reservation() {
        reset_for_test();
        set_reservation(FinishAction::Shutdown);
        let window = HWND(0x1464 as *mut _);
        with(|l| l.set_busy(window.0 as isize, true));
        forget_window(window);
        assert!(has_orphans());
        assert_eq!(reservation(), FinishAction::None);
        reset_for_test();
    }

    #[test]
    fn destroying_an_idle_window_changes_nothing() {
        let mut ledger = Ledger::default();
        ledger.set_busy(1, true);
        ledger.set_busy(1, false);
        assert!(!ledger.forget(1));
        assert!(ledger.all_idle());
    }

    /// 処理中のまま壊れた窓のジョブは走り続ける（`JobManager` は止めない）のに、完了は
    /// もう数えられない。外して落ち着いた扱いにすると、その書き込み中に電源を落とす。
    #[test]
    fn destroying_a_busy_window_keeps_the_process_busy() {
        let mut ledger = Ledger::default();
        ledger.set_busy(1, true);
        ledger.set_busy(2, true);
        ledger.set_busy(2, false);
        assert!(ledger.forget(1), "処理中の窓は孤児として数える");
        assert!(
            !ledger.all_idle(),
            "孤児のジョブがあるのに落ち着いた扱いになった"
        );

        // 壊れた窓のハンドル値が新しい窓に再利用されても、孤児は消えない。
        assert!(!ledger.set_busy(1, true));
        assert!(
            !ledger.set_busy(1, false),
            "再利用された窓の書き込みで落ち着いた"
        );
        assert!(!ledger.all_idle());
    }

    #[test]
    fn reservation_defaults_to_none() {
        assert_eq!(Ledger::default().reservation(), FinishAction::None);
    }

    #[test]
    fn tick_aborts_when_reservation_is_gone() {
        assert_eq!(tick_decision(30, false, true, false), Tick::Abort);
    }

    #[test]
    fn tick_aborts_when_a_job_is_running_again() {
        assert_eq!(tick_decision(30, true, false, false), Tick::Abort);
        assert_eq!(
            tick_decision(30, true, false, true),
            Tick::Abort,
            "止める理由は待つ理由より先に見る"
        );
    }

    #[test]
    fn tick_pauses_while_a_modal_is_open() {
        assert_eq!(tick_decision(30, true, true, true), Tick::Pause);
        assert_eq!(
            tick_decision(1, true, true, true),
            Tick::Pause,
            "残り 1 秒でもモーダルがあれば実行しない"
        );
    }

    #[test]
    fn tick_counts_down_and_executes_at_zero() {
        assert_eq!(tick_decision(30, true, true, false), Tick::Continue(29));
        assert_eq!(tick_decision(2, true, true, false), Tick::Continue(1));
        assert_eq!(tick_decision(1, true, true, false), Tick::Execute);
    }

    #[test]
    fn running_sequence_counts_as_busy() {
        use crate::presentation::windows::window_state::CommandSequence;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        reset_for_test();
        let window = HWND(0x1460 as *mut _);
        let mut state = create_test_state();
        state.ui.main_window = Some(window);
        state.ui.command_sequence = Some(CommandSequence::new(Vec::new(), window));
        sync_window(&state);
        assert!(!all_idle(), "列が走っている窓は処理中");

        state.ui.command_sequence = None;
        sync_window(&state);
        assert!(all_idle());
        reset_for_test();
    }

    /// 列（#1536）のステップの合間はジョブの件数が 0 でも窓は処理中——注意喚起（#2669）が
    /// ステップごとに鳴らない根拠。
    #[test]
    fn a_running_sequence_keeps_the_window_busy_between_steps() {
        use crate::presentation::windows::window_state::CommandSequence;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        reset_for_test();
        let window = HWND(0x2669 as *mut _);
        let mut state = create_test_state();
        state.ui.main_window = Some(window);
        state.ui.command_sequence = Some(CommandSequence::new(Vec::new(), window));
        state.ui.processing_tasks_count = 1;
        sync_window(&state);
        state.ui.processing_tasks_count = 0;
        sync_window(&state);
        assert!(
            window_busy(window),
            "ステップの合間に落ち着いた扱いになった"
        );

        state.ui.command_sequence = None;
        sync_window(&state);
        assert!(!window_busy(window));
        reset_for_test();
    }

    #[test]
    fn pending_jobs_count_as_busy() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        reset_for_test();
        let window = HWND(0x1461 as *mut _);
        let mut state = create_test_state();
        state.ui.main_window = Some(window);
        state.ui.processing_tasks_count = 1;
        sync_window(&state);
        assert!(!all_idle());

        state.ui.processing_tasks_count = 0;
        sync_window(&state);
        assert!(all_idle());
        reset_for_test();
    }
}
