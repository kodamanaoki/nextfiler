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
//! | 待つもの | 数える場所（どれも合流点 1 か所） |
//! | :--- | :--- |
//! | 汎用経路のジョブ | 投入: `FileOperationController::record_job_submission`／完了: `handle_file_op_complete` |
//! | モーダル・ポップアップ | 投函: `try_post_app_message`／配送の出口: `app_messages::handle` の末尾 |
//! | 一覧の再列挙 | 各ペインの `in_flight_listing`（コピー後の再列挙まで待ち、次のステップを古い一覧へ効かせない） |
//!
//! 3 つとも空になったらステップは落ち着いた。見直しは**投函で**行う
//! （[`AppMessage::AdvanceCommandSequence`]）——落ち着いたと分かる地点はどれも別の処理の途中なので、
//! そこで次のコマンドを走らせると完了処理の残りより先に動く。
//!
//! # 止める条件
//!
//! - ジョブが失敗・キャンセルされた
//! - 実行する直前のステップが今の文脈で無効（`Command::enabled`）
//! - **モーダルを開いたのにジョブが 1 つも起きずに閉じた**——キャンセルとみなす。
//!   `["copy", "delete"]` で宛先ダイアログを閉じたのに削除へ進む事故を構造で防ぐための規則で、
//!   OK で同期に完了するモーダル（パターンマーク等）の後でも止まる。配送先は OK/キャンセルを
//!   返さない（100 を超える腕を改修しない限り区別できない）ので、迷ったら止まる側へ倒す。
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
/// スレッドローカルに置く。**数えるのは列が走っている間に、このスレッドで投函したものだけ**——
/// 背景スレッドの投函や列の外の投函まで数えると、配送で戻す分が列の待っているモーダルの分を
/// 打ち消す。数えたかどうかは投函に印（`WPARAM_COUNTED_MODAL`）として載り、配送の出口は印の
/// あるものだけを戻す。
pub mod modal_track {
    use std::cell::Cell;

    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub(super) struct Snapshot {
        /// 投函したがまだ配送が戻っていない数。
        pub pending: usize,
        /// 今のステップがモーダルを 1 つでも投函したか。
        pub opened: bool,
    }

    thread_local! {
        /// このスレッドで走っている列の数（窓ごとに 1 本、窓は同じ UI スレッドに乗る）。
        static RUNNING: Cell<usize> = const { Cell::new(0) };
        static TRACK: Cell<Snapshot> = const { Cell::new(Snapshot { pending: 0, opened: false }) };
    }

    /// 投函の直前に呼ぶ。数える投函なら数を進めて `true`（呼び出し側は印を付ける）。
    pub fn note_posting(
        msg: &crate::presentation::windows::main_window::app_message::AppMessage,
    ) -> bool {
        if RUNNING.with(Cell::get) == 0 || !msg.opens_modal_loop() {
            return false;
        }
        TRACK.with(|t| {
            let mut s = t.get();
            s.pending += 1;
            s.opened = true;
            t.set(s);
        });
        true
    }

    /// 印の付いた投函の配送が戻った（または投函に失敗した）。
    pub fn note_delivered() {
        TRACK.with(|t| {
            let mut s = t.get();
            s.pending = s.pending.saturating_sub(1);
            t.set(s);
        });
    }

    pub(super) fn snapshot() -> Snapshot {
        TRACK.with(Cell::get)
    }

    /// ステップを始める。「開いたか」だけを戻す——前のステップのモーダルが閉じきるまで
    /// 次へは進まないので、ここで `pending` が残っていることは無い。
    pub(super) fn begin_step() {
        TRACK.with(|t| {
            let mut s = t.get();
            s.opened = false;
            t.set(s);
        });
    }

    /// 列が走っている間だけ数えるための札。列（[`CommandSequence`](super::CommandSequence)）が
    /// 持ち、落とせば数えるのをやめる——列を外す経路（完了・中止・窓の破棄）のどれでも外れる。
    #[derive(Debug)]
    pub(super) struct Running(());

    impl Running {
        pub(super) fn acquire() -> Self {
            RUNNING.with(|r| r.set(r.get() + 1));
            Running(())
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let left = RUNNING.with(|r| {
                let left = r.get().saturating_sub(1);
                r.set(left);
                left
            });
            if left == 0 {
                // 走っている列が無くなったら数を捨てる。残っていても待つ相手がいない。
                TRACK.with(|t| t.set(Snapshot::default()));
            }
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
    fn new(steps: Vec<&'static Command>) -> Self {
        Self {
            steps,
            next: 0,
            current: None,
            check_posted: false,
            _running: modal_track::Running::acquire(),
        }
    }
}

/// 実行したステップ 1 つぶんの待ち。
#[derive(Debug, Default)]
struct StepWatch {
    /// `steps` での位置（トーストに名前を出すため）。
    index: usize,
    /// 投入されてまだ完了していないジョブ。
    jobs: HashSet<JobId>,
    /// ジョブを 1 つでも投入したか（完了して `jobs` から消えても残る）。
    submitted: bool,
    /// 止める理由が決まっていれば、その理由。
    halt: Option<Halt>,
}

/// 列を止める理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    /// ステップのジョブが失敗した。
    Failed,
    /// ジョブがキャンセルされた、またはモーダルがジョブを起こさずに閉じた。
    Cancelled,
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

/// ステップの待ちと、モーダル・一覧の状態から、次に何をするかを決める（純関数）。
///
/// **止める理由は待ちより先に見る。** 失敗したジョブがあれば、残りのジョブやエラー表示の
/// モーダルを待たずに止めてよい——止めても後続のステップを走らせないだけで、走っている
/// ものには触らない。
fn judge(watch: &StepWatch, modal: modal_track::Snapshot, listing_in_flight: bool) -> Verdict {
    if let Some(halt) = watch.halt {
        return Verdict::Halt(halt);
    }
    if !watch.jobs.is_empty() || modal.pending > 0 || listing_in_flight {
        return Verdict::Wait;
    }
    // モーダルを開いたのにジョブが起きなかった＝キャンセルとみなす（モジュールコメント）。
    if modal.opened && !watch.submitted {
        return Verdict::Halt(Halt::Cancelled);
    }
    Verdict::Next
}

/// 内蔵コマンドの列の起動と進行（#1536）。
pub struct CommandSequenceController;

impl CommandSequenceController {
    /// 登録の列を始める。名前を全部解決できなければ 1 歩も始めない。
    ///
    /// 最初のステップも**投函してから**実行する。ここは入口（パレット・キー・ランチャー）の
    /// 処理の途中で、その後始末（パレットを畳む等）より先にステップが動かないようにする。
    pub fn start(state: &mut WindowState, entry: &UserCommandConfig, window: HWND) {
        use crate::presentation::command_registry::user_entries;

        if state.ui.command_sequence.is_some() {
            Self::toast(state, crate::fl!("toast-command-sequence-busy"));
            return;
        }
        match user_entries::resolve_steps(&entry.steps()) {
            Ok(steps) => {
                state.ui.command_sequence = Some(CommandSequence::new(steps));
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

    /// 印の付いたモーダルの配送が戻った（[`modal_track`] のモジュールコメント）。
    ///
    /// # Safety
    ///
    /// UI スレッドから呼ぶこと。`state_ptr` は有効な `WindowState` を指すか null であること。
    /// 呼ぶ時点で `state_ptr` からの借用が他に生きていないこと（配送のアームが戻った後）。
    pub unsafe fn on_counted_modal_delivered(window: HWND, state_ptr: *mut WindowState) {
        modal_track::note_delivered();
        if !state_ptr.is_null() {
            Self::schedule_check(unsafe { &mut *state_ptr }, window);
        }
    }

    /// 汎用経路のジョブが投入された（`record_job_submission`）。
    pub fn on_job_submitted(state: &mut WindowState, id: JobId) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.jobs.insert(id);
            watch.submitted = true;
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
        let Some(sequence) = state.ui.command_sequence.as_mut() else {
            return;
        };
        sequence.check_posted = false;

        if let Some(watch) = &sequence.current {
            match judge(watch, modal_track::snapshot(), listing_in_flight) {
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
        if let Some(sequence) = state.ui.command_sequence.as_mut() {
            sequence.current = Some(StepWatch {
                index: sequence.next,
                ..Default::default()
            });
            sequence.next += 1;
        }
        modal_track::begin_step();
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
        let step = step.to_string();
        let message = match halt {
            Halt::Failed => crate::fl!("toast-command-sequence-failed", step = step),
            Halt::Cancelled => crate::fl!("toast-command-sequence-cancelled", step = step),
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
    /// 今のステップが待っているジョブ（テストが完了通知を組むのに使う）。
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

    fn modal(pending: usize, opened: bool) -> modal_track::Snapshot {
        modal_track::Snapshot { pending, opened }
    }

    /// 落ち着いたかの判定（純関数）。止める理由は待ちより先、モーダルが開いてジョブが
    /// 起きなければ止める、が要点。
    #[test]
    fn judge_waits_for_jobs_modals_and_listings() {
        let idle = modal(0, false);
        assert_eq!(
            judge(&watch(), idle, false),
            Verdict::Next,
            "何も起きていない"
        );

        let mut busy = watch();
        busy.jobs.insert(JobId::from_raw(7));
        busy.submitted = true;
        assert_eq!(judge(&busy, idle, false), Verdict::Wait, "ジョブ待ち");
        assert_eq!(
            judge(&watch(), modal(1, true), false),
            Verdict::Wait,
            "モーダル待ち"
        );
        assert_eq!(judge(&watch(), idle, true), Verdict::Wait, "列挙待ち");

        let mut done = watch();
        done.submitted = true;
        assert_eq!(
            judge(&done, modal(0, true), false),
            Verdict::Next,
            "モーダルの後でジョブが起きて済んだ"
        );
        assert_eq!(
            judge(&watch(), modal(0, true), false),
            Verdict::Halt(Halt::Cancelled),
            "モーダルが閉じたのにジョブが起きなかった＝キャンセル"
        );

        let mut failed = watch();
        failed.jobs.insert(JobId::from_raw(8));
        failed.halt = Some(Halt::Failed);
        assert_eq!(
            judge(&failed, modal(1, true), true),
            Verdict::Halt(Halt::Failed),
            "止める理由は待ちより先に見る"
        );
    }

    fn running_state() -> WindowState {
        let mut state = create_test_state();
        let mut sequence = CommandSequence::new(Vec::new());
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

    /// 列が走っていなければ、投入・完了の知らせは何もしない（列の外の操作に影響しない）。
    #[test]
    fn hooks_are_inert_without_a_sequence() {
        let mut state = create_test_state();
        CommandSequenceController::on_job_submitted(&mut state, JobId::from_raw(1));
        CommandSequenceController::on_job_complete(&mut state, JobId::from_raw(1), &Ok(()));
        assert!(state.ui.command_sequence.is_none());
    }

    /// モーダルを数えるのは**列が走っている間**の、モーダルループを回す投函だけ。
    /// 列が外れたら数は捨てる。
    #[test]
    fn modal_posts_are_counted_only_while_a_sequence_runs() {
        let overflow = AppMessage::ShowCommandOverflow { x: 0, y: 0 };
        assert!(
            !modal_track::note_posting(&overflow),
            "列の外の投函を数えた"
        );

        let sequence = CommandSequence::new(Vec::new());
        modal_track::begin_step();
        assert!(
            !modal_track::note_posting(&AppMessage::SettingsChanged),
            "モーダルを開かない投函を数えた"
        );
        assert!(modal_track::note_posting(&overflow));
        assert_eq!(modal_track::snapshot(), modal(1, true));
        modal_track::note_delivered();
        assert_eq!(modal_track::snapshot(), modal(0, true));

        assert!(modal_track::note_posting(&overflow));
        drop(sequence);
        assert_eq!(
            modal_track::snapshot(),
            modal(0, false),
            "列が外れたのに数が残った"
        );
    }
}
