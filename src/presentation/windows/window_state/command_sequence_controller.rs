//! 内蔵コマンドの列を順に実行する（#1536）。
//!
//! `[[user_commands]]` に `steps = ["select-all", "clipboard-copy"]` と書いた登録は、外部
//! プロセスを起こす代わりに、名前を並べた内蔵コマンドを**前のステップが落ち着いてから**
//! 1 つずつ実行する。
//!
//! # 「落ち着いた」をどう測るか
//!
//! 内蔵コマンドは `CommandHandler::handle` で同期に呼べるが、戻り値は常に同じで、戻った時点で
//! 何が起きたか（同期で済んだ・ジョブを投入した・モーダルを投函した・門番で何もしなかった）は
//! 分からない。そこでコマンドの中身を分類せず、**起きたことを外から数える**:
//!
//! | 待つもの | 数える場所 |
//! | :--- | :--- |
//! | ステップの開始後に採番されたジョブ（種別を問わない） | `JobManager::has_pending_since`（開始時の `next_job_id` が目印） |
//! | 汎用経路のジョブの結末 | 投入: `FileOperationController::record_job_submission`／完了: `handle_file_op_complete` |
//! | モーダル・ポップアップ | 投函: `try_post_app_message`／配送の出口: `app_messages::handle` の末尾 |
//! | 一覧の再列挙の反映 | 各ペインの `in_flight_listing`（コピー後の再列挙まで待ち、次のステップを古い一覧へ効かせない） |
//!
//! ジョブを種別を問わず数えるのは、**ジョブの前に結果を専用メッセージで運ぶ段を挟む**コマンドが
//! あるため（`duplicate` は複製名の解決 `RESOLVE_DUPLICATE_NAME` を済ませてから複製を投入する）。
//! その段は UI 側の記帳を通らないので、汎用経路の記帳だけを見ると何も起きていないように見え、
//! 名前の解決中に次のステップが走る（セルフレビュー high）。registry からの削除は完了通知より
//! 前なので、空になった時点で結果のメッセージも投函済み＝その配送で起きた続き（モーダル・
//! 本体のジョブ）は配送の後で数えられている。
//!
//! 全部が空になったらステップは落ち着いた。見直しは**投函で**行う
//! （[`AppMessage::AdvanceCommandSequence`]）——落ち着いたと分かる地点はどれも別の処理の途中なので、
//! そこで次のコマンドを走らせると完了処理の残りより先に動く。
//!
//! # 止める条件
//!
//! - ジョブが失敗・キャンセルされた
//! - 実行する直前に、そのステップが今の文脈で無効（`Command::enabled`）
//! - **モーダルが、その配送の間にジョブも次のモーダルも起こさずに閉じた**——キャンセルとみなす。
//!   `["copy", "delete"]` で宛先ダイアログを閉じたのに削除へ進む事故を構造で防ぐための規則で、
//!   OK で同期に完了するモーダル（パターンマーク等）の後でも止まる。配送先は OK/キャンセルを
//!   返さない（100 を超える腕を改修しない限り区別できない）ので、迷ったら止まる側へ倒す。
//!
//!   判定は**モーダル 1 つの配送ごと**に行う（配送の前後でジョブの投入数と数えた投函数を比べる）。
//!   ステップ全体で「ジョブが一度でも起きたか」を見ると、走査ジョブの**後で**開く確認
//!   （条件付き削除 `delete-filtered`: 走査 → 完了 → 削除確認）をキャンセルしても、走査のぶんで
//!   起きた扱いになり、後続のステップがキャンセルした対象へ進む（PR #2662 レビュー P1）。
//!   配送の間に次のモーダルを投函したもの（宛先の選択 → 操作前の確認）は続きがあるので止めず、
//!   その次のモーダルの配送で同じ判定をする。配送の間に**結果を専用メッセージで運ぶ続きの
//!   ジョブ**を起こしたもの（複製数を指定した複製の名前解決 → 複製, #2677）も続きがあるので
//!   止めない——そのジョブは汎用経路の記帳を通らないので、投入側が
//!   [`CommandSequenceController::on_continuation_submitted`] で知らせる。ジョブそのものの待ちは
//!   `has_pending_since` が持ち、本体のジョブは結果の配送で汎用経路から数えられる。
//! - 列が走っている間に、もう一度 steps の登録を起動した——**新しい列は始めず、走っている列を
//!   止める**。待ちが解けない（遅い場所の再列挙など）ときに、利用者が列を外す唯一の手段になる。
//!
//! [`AppMessage::AdvanceCommandSequence`]: crate::presentation::windows::main_window::app_message::AppMessage::AdvanceCommandSequence

use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

use crate::application::job_manager::JobId;
use crate::domain::config::UserCommandConfig;
use crate::domain::error::AppError;
use crate::presentation::command_registry::Command;
use crate::presentation::windows::window_state::WindowState;

/// 列が待つモーダルの数え方（#1536）。
///
/// 投函（`try_post_app_message`）と配送の出口は `WindowState` を持たないので、数は UI スレッドの
/// スレッドローカルに**窓ごと**に置く。複数の窓（#798）は同じ UI スレッドに乗り、モーダルは
/// owner の窓しか止めないので、別の窓で開いたダイアログを数えると、その窓の列が止まったり
/// （ジョブの無いダイアログ＝キャンセル扱い）待ち続けたりする（セルフレビュー medium）。
///
/// **数えるのは、列が走っている窓へ投函したものだけ**——背景スレッドの投函や列の外の投函まで
/// 数えると、配送で戻す分が列の待っているモーダルの分を打ち消す。数えたかどうかは投函に印
/// （`WPARAM_COUNTED_MODAL`）として載り、配送の出口は印のあるものだけを戻す。
pub mod modal_track {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use windows::Win32::Foundation::HWND;

    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub(super) struct Snapshot {
        /// 投函したがまだ配送が戻っていない数。
        pub pending: usize,
        /// 列が始まってから数えた投函の総数（減らない）。配送の前後で比べ、その配送の間に
        /// 次のモーダルが投函されたかを見る。
        pub posted: usize,
    }

    thread_local! {
        /// 列が走っている窓ごとの数。鍵は窓のハンドル値。列が無い窓は載っていない。
        static TRACK: RefCell<HashMap<isize, Snapshot>> = RefCell::new(HashMap::new());
    }

    fn key(window: HWND) -> isize {
        window.0 as isize
    }

    fn update(window: HWND, f: impl FnOnce(&mut Snapshot)) -> bool {
        TRACK.with(|t| match t.borrow_mut().get_mut(&key(window)) {
            Some(snapshot) => {
                f(snapshot);
                true
            }
            None => false,
        })
    }

    /// 投函の直前に呼ぶ。数える投函なら数を進めて `true`（呼び出し側は印を付ける）。
    pub fn note_posting(
        window: HWND,
        msg: &crate::presentation::windows::main_window::app_message::AppMessage,
    ) -> bool {
        msg.opens_modal_loop()
            && update(window, |s| {
                s.pending += 1;
                s.posted += 1;
            })
    }

    /// 印の付いた投函の配送が戻った（または投函に失敗した）。
    pub fn note_delivered(window: HWND) {
        update(window, |s| s.pending = s.pending.saturating_sub(1));
    }

    pub(super) fn snapshot(window: HWND) -> Snapshot {
        TRACK.with(|t| t.borrow().get(&key(window)).copied().unwrap_or_default())
    }

    /// 列が走っている間だけ、その窓への投函を数えるための札。列
    /// （[`CommandSequence`](super::CommandSequence)）が持ち、落とせば数えるのをやめて数も捨てる
    /// ——列を外す経路（完了・中止・窓の破棄）のどれでも外れる。
    #[derive(Debug)]
    pub(super) struct Running(isize);

    impl Running {
        pub(super) fn acquire(window: HWND) -> Self {
            TRACK.with(|t| t.borrow_mut().insert(key(window), Snapshot::default()));
            Running(key(window))
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            TRACK.with(|t| t.borrow_mut().remove(&self.0));
        }
    }
}

/// 実行中の内蔵コマンドの列（#1536）。`WindowState::ui.command_sequence` に置く。
pub struct CommandSequence {
    /// 解決済みのステップ。起動時に全部を解決してから始める（途中で名前が引けずに止まる、
    /// を作らない）。
    steps: Vec<&'static Command>,
    /// 次に実行するステップの位置。
    next: usize,
    /// 実行したステップの待ち。最初のステップを実行するまでは `None`。
    current: Option<StepWatch>,
    /// 見直しを投函済みで、まだ受け取っていない。続けて何度も投函しないため。
    check_posted: bool,
    _running: modal_track::Running,
}

impl std::fmt::Debug for CommandSequence {
    // `Command` は関数ポインタを抱えていて `Debug` を持たないので、名前だけを出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandSequence")
            .field(
                "steps",
                &self.steps.iter().map(|c| c.name).collect::<Vec<_>>(),
            )
            .field("next", &self.next)
            .field("current", &self.current)
            .field("check_posted", &self.check_posted)
            .finish()
    }
}

impl CommandSequence {
    pub(crate) fn new(steps: Vec<&'static Command>, window: HWND) -> Self {
        Self {
            steps,
            next: 0,
            current: None,
            check_posted: false,
            _running: modal_track::Running::acquire(window),
        }
    }
}

/// 実行したステップ 1 つぶんの待ち。
#[derive(Debug, Default)]
struct StepWatch {
    /// `steps` での位置（トーストに名前を出すため）。
    index: usize,
    /// ステップを始める直前の `next_job_id`。これ以降に採番されたジョブが残っている間は待つ。
    /// ジョブマネージャーが無ければ `None`（数えるものが無い）。
    first_job: Option<JobId>,
    /// 汎用経路で投入されてまだ完了していないジョブ（結末を控えるため）。
    jobs: HashSet<JobId>,
    /// 汎用経路で投入したジョブの数と、続きのジョブ（[`CommandSequenceController::on_continuation_submitted`]）
    /// の数の和（減らない）。モーダルの配送の前後で比べ、その配送がジョブを起こしたかを見る。
    submissions: usize,
    /// 止める理由が決まっていれば、その理由。
    halt: Option<Halt>,
}

/// 列を止める理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    /// ステップのジョブが失敗した。
    Failed,
    /// ステップのジョブがキャンセルされた。
    Cancelled,
    /// ステップが開いたモーダルが、ジョブも次のモーダルも起こさずに閉じた（キャンセルとみなす）。
    DialogClosed,
    /// 実行する直前のステップが今の文脈で無効だった。
    Disabled,
}

/// 今のステップをどうするか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// まだ落ち着いていない。
    Wait,
    /// 落ち着いた。次のステップへ（無ければ列を終える）。
    Next,
    /// 列を止める。
    Halt(Halt),
}

/// 見直しの時点で、ステップの外から見えている状態。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Outside {
    modal: modal_track::Snapshot,
    /// ステップの開始後に採番されたジョブが残っている。
    jobs_pending: bool,
    /// どれかのペインが一覧の読み込み結果をまだ反映していない。
    listing_in_flight: bool,
}

/// ステップの待ちと外の状態から、次に何をするかを決める（純関数）。
///
/// **止める理由は待ちより先に見る。** 失敗したジョブがあれば、残りのジョブやエラー表示の
/// モーダルを待たずに止めてよい——止めても後続のステップを走らせないだけで、走っている
/// ものには触らない。
fn judge(watch: &StepWatch, outside: Outside) -> Verdict {
    if let Some(halt) = watch.halt {
        return Verdict::Halt(halt);
    }
    if !watch.jobs.is_empty()
        || outside.jobs_pending
        || outside.modal.pending > 0
        || outside.listing_in_flight
    {
        return Verdict::Wait;
    }
    Verdict::Next
}

/// モーダル 1 つの配送の前に控える値（[`CommandSequenceController::on_counted_modal_opening`]）。
/// 配送の後に同じ値なら、その配送はジョブも次のモーダルも起こさなかった。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryMark {
    submissions: usize,
    posted: usize,
}

/// 内蔵コマンドの列の起動と進行（#1536）。
pub struct CommandSequenceController;

impl CommandSequenceController {
    /// 登録の列を始める。名前を全部解決できなければ 1 歩も始めない。
    ///
    /// **列が走っていれば、新しい列は始めずに走っている列を止める**（モジュールコメント）。
    ///
    /// 最初のステップも**投函してから**実行する。ここは入口（パレット・キー・ランチャー）の
    /// 処理の途中で、その後始末（パレットを畳む等）より先にステップが動かないようにする。
    pub fn start(state: &mut WindowState, entry: &UserCommandConfig, window: HWND) {
        use crate::presentation::command_registry::user_entries;

        if state.ui.command_sequence.take().is_some() {
            crate::presentation::windows::finish_action::sync_window(state);
            log::info!("command sequence: 実行中にもう一度起動されたので止めた");
            Self::toast(state, crate::fl!("toast-command-sequence-stopped"));
            return;
        }
        match user_entries::resolve_steps(&entry.steps()) {
            Ok(steps) => {
                state.ui.command_sequence = Some(CommandSequence::new(steps, window));
                // 列が走っている間は完了時アクション（#1460）の「処理中」に数える。
                crate::presentation::windows::finish_action::sync_window(state);
                Self::schedule_check(state, window);
            }
            Err(problem) => {
                let message = crate::infrastructure::i18n::tr_args(
                    problem.message_key(),
                    &[("name", problem.name().to_string())],
                );
                Self::toast(state, message);
            }
        }
    }

    /// 見直しを投函する（列が走っていなければ、または投函済みなら何もしない）。
    pub fn schedule_check(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(sequence) = state.ui.command_sequence.as_mut() else {
            return;
        };
        if sequence.check_posted {
            return;
        }
        sequence.check_posted = post_app_message(window, AppMessage::AdvanceCommandSequence);
    }

    /// 印の付いたモーダルを配送する直前に呼び、比べる値を控える（[`DeliveryMark`]）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`state_ptr` は有効な `WindowState` を指すか null であること。
    /// 呼ぶ時点で `state_ptr` からの借用が他に生きていないこと（配送のアームに入る前）。
    pub unsafe fn on_counted_modal_opening(
        window: HWND,
        state_ptr: *mut WindowState,
    ) -> DeliveryMark {
        let submissions = (!state_ptr.is_null())
            .then(|| unsafe { &*state_ptr })
            .and_then(|state| state.ui.command_sequence.as_ref())
            .and_then(|sequence| sequence.current.as_ref())
            .map_or(0, |watch| watch.submissions);
        DeliveryMark {
            submissions,
            posted: modal_track::snapshot(window).posted,
        }
    }

    /// 印の付いたモーダルの配送が戻った（[`modal_track`] のモジュールコメント）。
    ///
    /// 配送の間にジョブも次のモーダルも起きていなければ、キャンセルとみなして止める理由を
    /// 立てる（モジュールコメント「止める条件」）。止めるのは見直しの時点。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`state_ptr` は有効な `WindowState` を指すか null であること。
    /// 呼ぶ時点で `state_ptr` からの借用が他に生きていないこと（配送のアームが戻った後）。
    pub unsafe fn on_counted_modal_delivered(
        window: HWND,
        state_ptr: *mut WindowState,
        mark: DeliveryMark,
    ) {
        modal_track::note_delivered(window);
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };
        let posted = modal_track::snapshot(window).posted;
        if let Some(watch) = Self::watch_mut(state)
            && watch.submissions == mark.submissions
            && posted == mark.posted
        {
            watch.halt.get_or_insert(Halt::DialogClosed);
        }
        Self::schedule_check(state, window);
    }

    /// 汎用経路のジョブが投入された（`record_job_submission`）。
    pub fn on_job_submitted(state: &mut WindowState, id: JobId) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.jobs.insert(id);
            watch.submissions += 1;
        }
    }

    /// 汎用経路を通らない**続きのジョブ**を投入した（#2677）。結果を専用メッセージで運び、
    /// その配送で本体のジョブを投入するもの——複製数を指定した複製の名前解決が該当する。
    ///
    /// モーダルの配送の中でこれを起こしたなら、そのモーダルは閉じて終わったのではなく続きが
    /// ある。知らせないと、確定したのに配送の前後で何も起きていないように見え、キャンセルとして
    /// 列が止まる（PR #2693 レビュー P2）。ジョブの結末は待たない（`jobs` へ入れない）——
    /// 完了までの待ちは `has_pending_since` が持ち、失敗は本体のジョブの側で数える。
    pub fn on_continuation_submitted(state: &mut WindowState) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.submissions += 1;
        }
    }

    /// 汎用経路のジョブが完了した（`handle_file_op_complete`）。今のステップが待っている
    /// ジョブなら結末を控える。
    pub fn on_job_complete(state: &mut WindowState, id: JobId, result: &Result<(), AppError>) {
        let Some(watch) = Self::watch_mut(state) else {
            return;
        };
        if !watch.jobs.remove(&id) {
            return;
        }
        if let Err(error) = result {
            watch
                .halt
                .get_or_insert(if matches!(error, AppError::OperationCancelled) {
                    Halt::Cancelled
                } else {
                    Halt::Failed
                });
        }
    }

    /// 見直し（[`AppMessage::AdvanceCommandSequence`] の配送先）。今のステップが落ち着いて
    /// いれば次のステップを実行し、止める理由があれば列を外して知らせる。
    ///
    /// [`AppMessage::AdvanceCommandSequence`]: crate::presentation::windows::main_window::app_message::AppMessage::AdvanceCommandSequence
    pub fn advance(state: &mut WindowState, window: HWND) {
        let listing_in_flight = Self::listing_in_flight(state);
        let job_manager = state.services.job_manager.as_ref();
        let jobs_pending = |watch: &StepWatch| {
            watch
                .first_job
                .zip(job_manager)
                .is_some_and(|(first, jm)| jm.has_pending_since(first))
        };
        let Some(sequence) = state.ui.command_sequence.as_mut() else {
            return;
        };
        sequence.check_posted = false;

        if let Some(watch) = &sequence.current {
            let outside = Outside {
                modal: modal_track::snapshot(window),
                jobs_pending: jobs_pending(watch),
                listing_in_flight,
            };
            match judge(watch, outside) {
                Verdict::Wait => return,
                Verdict::Halt(halt) => {
                    let step = sequence.steps[watch.index].name;
                    Self::halt(state, halt, step);
                    return;
                }
                Verdict::Next => {}
            }
        }

        let Some(&command) = sequence.steps.get(sequence.next) else {
            state.ui.command_sequence = None;
            crate::presentation::windows::finish_action::sync_window(state);
            return;
        };
        // 有効かは**実行する直前の文脈**で見る。前のステップが選択や場所を変えるので、
        // 始める時点でまとめて見ても意味が無い。
        let context =
            crate::presentation::windows::window_state::StatusUiController::command_context(state);
        if !(command.enabled)(&context) {
            Self::halt(state, Halt::Disabled, command.name);
            return;
        }
        let first_job = state
            .services
            .job_manager
            .as_ref()
            .map(|jm| jm.next_job_id());
        if let Some(sequence) = state.ui.command_sequence.as_mut() {
            sequence.current = Some(StepWatch {
                index: sequence.next,
                first_job,
                ..Default::default()
            });
            sequence.next += 1;
        }
        log::info!("command sequence: {} を実行", command.name);
        // パレット・キー入力と同じく直に呼ぶ（`SendMessageW` で自窓へ回すと `&mut WindowState`
        // が二重になる）。
        unsafe {
            crate::presentation::command_handler::CommandHandler::handle(
                window,
                state,
                WPARAM(command.id),
                LPARAM(0),
            );
        }
        // 同期で済んだステップはここで落ち着いている。ジョブやモーダルを起こしたステップは
        // 見直しの時点でまだ待ちが残っているので、完了・配送の出口がもう一度投函する。
        Self::schedule_check(state, window);
    }

    /// 列を外し、止めた理由を知らせる。
    fn halt(state: &mut WindowState, halt: Halt, step: &str) {
        state.ui.command_sequence = None;
        crate::presentation::windows::finish_action::sync_window(state);
        let step = step.to_string();
        let message = match halt {
            Halt::Failed => crate::fl!("toast-command-sequence-failed", step = step),
            Halt::Cancelled => crate::fl!("toast-command-sequence-cancelled", step = step),
            Halt::DialogClosed => {
                crate::fl!("toast-command-sequence-after-dialog", step = step)
            }
            Halt::Disabled => crate::fl!("toast-command-sequence-disabled", step = step),
        };
        log::info!("command sequence: 中止 ({halt:?})");
        Self::toast(state, message);
    }

    fn toast(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }

    fn watch_mut(state: &mut WindowState) -> Option<&mut StepWatch> {
        state
            .ui
            .command_sequence
            .as_mut()
            .and_then(|sequence| sequence.current.as_mut())
    }

    /// どれかのペインの表示中のタブが一覧を読み込み中か。
    fn listing_in_flight(state: &WindowState) -> bool {
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .any(|pane| pane.active_tab().in_flight_listing.is_some())
    }
}

#[cfg(test)]
impl CommandSequenceController {
    /// 今のステップが待っている汎用経路のジョブ（テストが完了通知を組むのに使う）。
    pub(crate) fn awaited_jobs_for_test(state: &WindowState) -> Vec<JobId> {
        state
            .ui
            .command_sequence
            .as_ref()
            .and_then(|sequence| sequence.current.as_ref())
            .map(|watch| watch.jobs.iter().copied().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::main_window::app_message::AppMessage;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;

    fn watch() -> StepWatch {
        StepWatch::default()
    }

    fn modal(pending: usize, posted: usize) -> modal_track::Snapshot {
        modal_track::Snapshot { pending, posted }
    }

    fn outside(modal: modal_track::Snapshot) -> Outside {
        Outside {
            modal,
            ..Default::default()
        }
    }

    fn window(n: isize) -> HWND {
        HWND(n as *mut std::ffi::c_void)
    }

    /// 落ち着いたかの判定（純関数）。止める理由は待ちより先に見る、が要点。
    #[test]
    fn judge_waits_for_jobs_modals_and_listings() {
        let idle = outside(modal(0, 0));
        assert_eq!(judge(&watch(), idle), Verdict::Next, "何も起きていない");

        let mut busy = watch();
        busy.jobs.insert(JobId::from_raw(7));
        busy.submissions = 1;
        assert_eq!(judge(&busy, idle), Verdict::Wait, "汎用ジョブ待ち");
        assert_eq!(
            judge(
                &watch(),
                Outside {
                    jobs_pending: true,
                    ..idle
                }
            ),
            Verdict::Wait,
            "記帳を通らないジョブ（Dedicated）待ち"
        );
        assert_eq!(
            judge(&watch(), outside(modal(1, 1))),
            Verdict::Wait,
            "モーダル待ち"
        );
        assert_eq!(
            judge(
                &watch(),
                Outside {
                    listing_in_flight: true,
                    ..idle
                }
            ),
            Verdict::Wait,
            "列挙待ち"
        );

        assert_eq!(
            judge(&watch(), outside(modal(0, 1))),
            Verdict::Next,
            "閉じたモーダルは、配送の出口が止める理由を立てていなければ進む"
        );

        let mut failed = watch();
        failed.jobs.insert(JobId::from_raw(8));
        failed.halt = Some(Halt::Failed);
        assert_eq!(
            judge(
                &failed,
                Outside {
                    modal: modal(1, 1),
                    jobs_pending: true,
                    listing_in_flight: true,
                }
            ),
            Verdict::Halt(Halt::Failed),
            "止める理由は待ちより先に見る"
        );
    }

    fn running_state() -> WindowState {
        let mut state = create_test_state();
        let mut sequence = CommandSequence::new(Vec::new(), window(0));
        sequence.current = Some(StepWatch::default());
        state.ui.command_sequence = Some(sequence);
        state
    }

    fn halt_of(state: &WindowState) -> Option<Halt> {
        state.ui.command_sequence.as_ref()?.current.as_ref()?.halt
    }

    /// 完了の結末を待ちへ写す。失敗は `Failed`、キャンセルは `Cancelled`、成功は何も立てない。
    /// **待っていないジョブ**（列の外で投入されたもの）の結末では止めない。
    #[test]
    fn job_outcomes_map_to_halts_only_for_awaited_jobs() {
        let cases = [
            (Ok(()), None),
            (Err(AppError::OperationCancelled), Some(Halt::Cancelled)),
            (Err(AppError::PathNotFound("x".into())), Some(Halt::Failed)),
        ];
        for (result, expected) in cases {
            let mut state = running_state();
            let id = JobId::from_raw(1);
            CommandSequenceController::on_job_submitted(&mut state, id);
            CommandSequenceController::on_job_complete(
                &mut state,
                JobId::from_raw(2),
                &Err(AppError::PathNotFound("other".into())),
            );
            assert_eq!(halt_of(&state), None, "待っていないジョブの失敗で止めた");
            CommandSequenceController::on_job_complete(&mut state, id, &result);
            assert_eq!(halt_of(&state), expected, "{result:?}");
            assert!(CommandSequenceController::awaited_jobs_for_test(&state).is_empty());
        }
    }

    /// **列が走っている間は完了時アクション（#1460）の「処理中」に数え、外れたら外すこと。**
    ///
    /// 列の 4 つの出入り口（開始・走っている列の止め直し・完走・中止）のどれかで台帳を書き
    /// 忘れると、片方では次のステップの投入を待たずに電源操作へ進み、もう片方では列が
    /// 終わっても永久に発火しない。
    #[test]
    fn every_way_in_and_out_of_a_sequence_updates_the_finish_action_ledger() {
        use crate::domain::config::UserCommandConfig;
        use crate::presentation::windows::finish_action;

        let main = window(0x1466);
        let entry = UserCommandConfig {
            steps: Some(vec!["select-all".to_string()]),
            ..Default::default()
        };

        // 開始 → 止め直し（走っている列をもう一度起動する）。
        finish_action::reset_for_test();
        let mut state = create_test_state();
        state.ui.main_window = Some(main);
        CommandSequenceController::start(&mut state, &entry, main);
        assert!(state.ui.command_sequence.is_some(), "前提: 列が始まった");
        assert!(!finish_action::all_idle(), "開始で処理中にならない");
        CommandSequenceController::start(&mut state, &entry, main);
        assert!(state.ui.command_sequence.is_none(), "前提: 列が止まった");
        assert!(finish_action::all_idle(), "止め直しで処理中が外れない");

        // 完走（残りのステップが無い）。
        finish_action::reset_for_test();
        let mut state = running_state();
        state.ui.main_window = Some(main);
        finish_action::sync_window(&state);
        assert!(!finish_action::all_idle());
        CommandSequenceController::advance(&mut state, main);
        assert!(state.ui.command_sequence.is_none(), "前提: 列が完走した");
        assert!(finish_action::all_idle(), "完走で処理中が外れない");

        // 中止（待っていたジョブが失敗した）。止めた理由のトーストがステップ名を引くので、
        // 実在のステップを 1 つ持つ列にする。
        finish_action::reset_for_test();
        let mut state = create_test_state();
        state.ui.main_window = Some(main);
        let steps =
            crate::presentation::command_registry::user_entries::resolve_steps(&["select-all"])
                .expect("select-all が解決できない");
        let mut sequence = CommandSequence::new(steps, main);
        sequence.current = Some(StepWatch {
            halt: Some(Halt::Failed),
            ..Default::default()
        });
        sequence.next = 1;
        state.ui.command_sequence = Some(sequence);
        finish_action::sync_window(&state);
        assert!(!finish_action::all_idle());
        CommandSequenceController::advance(&mut state, main);
        assert!(state.ui.command_sequence.is_none(), "前提: 列が止まった");
        assert!(finish_action::all_idle(), "中止で処理中が外れない");
        finish_action::reset_for_test();
    }

    /// 列が走っていなければ、投入・完了の知らせは何もしない（列の外の操作に影響しない）。
    #[test]
    fn hooks_are_inert_without_a_sequence() {
        let mut state = create_test_state();
        CommandSequenceController::on_job_submitted(&mut state, JobId::from_raw(1));
        CommandSequenceController::on_job_complete(&mut state, JobId::from_raw(1), &Ok(()));
        assert!(state.ui.command_sequence.is_none());
    }

    /// モーダルを数えるのは**列が走っている窓へ**の、モーダルループを回す投函だけ。
    /// 別の窓への投函は数えない。列が外れたら数は捨てる。
    #[test]
    fn modal_posts_are_counted_per_window_only_while_a_sequence_runs() {
        let a = window(0x1000);
        let b = window(0x2000);
        let overflow = AppMessage::ShowCommandOverflow { x: 0, y: 0 };
        assert!(
            !modal_track::note_posting(a, &overflow),
            "列の外の投函を数えた"
        );

        let sequence = CommandSequence::new(Vec::new(), a);
        assert!(
            !modal_track::note_posting(a, &AppMessage::SettingsChanged),
            "モーダルを開かない投函を数えた"
        );
        assert!(
            !modal_track::note_posting(b, &overflow),
            "列の無い別の窓への投函を数えた"
        );
        assert_eq!(modal_track::snapshot(a), modal(0, 0));
        assert!(modal_track::note_posting(a, &overflow));
        assert_eq!(modal_track::snapshot(a), modal(1, 1));
        modal_track::note_delivered(b);
        assert_eq!(
            modal_track::snapshot(a),
            modal(1, 1),
            "別の窓の配送で減った"
        );
        modal_track::note_delivered(a);
        assert_eq!(modal_track::snapshot(a), modal(0, 1));

        assert!(modal_track::note_posting(a, &overflow));
        drop(sequence);
        assert_eq!(
            modal_track::snapshot(a),
            modal(0, 0),
            "列が外れたのに数が残った"
        );
        assert!(
            !modal_track::note_posting(a, &overflow),
            "列が外れた後も数えた"
        );
    }
}
