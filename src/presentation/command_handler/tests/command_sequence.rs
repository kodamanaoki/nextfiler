//! 内蔵コマンドの列（#1536）を入口から通すテスト。
//!
//! 入口（`CommandSequenceController::start` / `run_entry`）から通し、製品と同じ経路で
//! ステップを実行する。見直し（`AdvanceCommandSequence`）はテストでは投函が配送されない
//! ので、配送の代わりに `advance` を直に呼ぶ。

use super::*;
use crate::application::job_manager::{JobId, file_op};
use crate::domain::config::UserCommandConfig;
use crate::domain::error::AppError;
use crate::presentation::windows::file_operation_notifier::CompletePayload;
use crate::presentation::windows::window_state::{
    CommandSequenceController, MacroTarget, UserCommandController,
    file_operation_controller::FileOperationController,
};

type Calls = Arc<Mutex<Vec<String>>>;

fn null() -> HWND {
    HWND(std::ptr::null_mut())
}

fn steps_entry(steps: &[&str]) -> UserCommandConfig {
    UserCommandConfig {
        name: Some("まとめて".to_string()),
        steps: Some(steps.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    }
}

/// 削除の確認に答えるモックを据えた `TestSetup`。
fn setup_with_dialogs() -> (TestSetup, Arc<MockDialogService>) {
    let mut setup = TestSetup::new();
    let dialogs = Arc::new(MockDialogService::new());
    setup.state.services.dialog_service = dialogs.clone();
    (setup, dialogs)
}

/// 一覧に 2 件を据え、カーソルを先頭に置く。全選択が走ったかを見るための呼び出し記録を返す。
///
/// ジョブマネージャーを据える（`attach_job_manager_*`）なら**その後で**呼ぶ——据えるときの
/// 再列挙が一覧を差し替えうる。
fn seed(setup: &mut TestSetup) -> Calls {
    use crate::presentation::windows::window_state::FocusedPane;

    let view = crate::tests::mocks::MockListView::new();
    view.set_model(Box::new(FileItemModel::new(two_files())));
    *view.selected_index.lock().unwrap() = Some(0);
    let calls = view.calls.clone();
    setup.state.ui.pane_manager.panes[0]
        .active_tab_mut()
        .list_view = Some(Box::new(view));
    setup.state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    calls
}

fn selected_all(calls: &Calls) -> bool {
    calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == "select_all(true)")
}

fn start(setup: &mut TestSetup, steps: &[&str]) {
    CommandSequenceController::start(&mut setup.state, &steps_entry(steps), null());
}

fn advance(setup: &mut TestSetup) {
    CommandSequenceController::advance(&mut setup.state, null());
}

fn advance_pumped(setup: &mut TestSetup) {
    with_modal_pump(&mut setup.state, |s, w| {
        CommandSequenceController::advance(s, w)
    });
}

/// `["delete", "select-all"]` の削除ステップを確認の承認まで進め、待たれている削除ジョブの
/// id を返す。
fn run_approved_delete(setup: &mut TestSetup, dialogs: &MockDialogService) -> JobId {
    dialogs.push_delete_confirm_result(true);
    start(setup, &["delete", "select-all"]);
    advance_pumped(setup);
    let jobs = CommandSequenceController::awaited_jobs_for_test(&setup.state);
    assert_eq!(jobs.len(), 1, "承認した削除がジョブとして待たれていない");
    jobs[0]
}

/// 完了通知（`FileOpComplete`）の配送先を、製品と同じ関数で呼ぶ。
fn complete(setup: &mut TestSetup, job_id: JobId, result: Result<(), AppError>) {
    FileOperationController::handle_file_op_complete(
        &mut setup.state,
        null(),
        CompletePayload {
            job_id,
            op_type: file_op::DELETE_ITEMS,
            result,
            transfer_undo: None,
            transfer_report: None,
        },
    );
}

fn relisting(setup: &TestSetup) -> bool {
    setup
        .state
        .ui
        .pane_manager
        .panes
        .iter()
        .any(|p| p.active_tab().in_flight_listing.is_some())
}

/// 再列挙の完了（`ListDirComplete`）の代わりに、列挙中の印を外す。
fn finish_listings(setup: &mut TestSetup) {
    for pane in &mut setup.state.ui.pane_manager.panes {
        pane.active_tab_mut().in_flight_listing = None;
    }
}

/// **規則①**: モーダル（削除の確認）を開いたステップが、ジョブを起こさずに閉じたら列を
/// 止める。キャンセルした削除の後で次のステップへ進むと、`["copy", "delete"]` で宛先を
/// 選ばなかったのに出所が消える形になる。
#[test]
fn a_modal_closed_without_a_job_stops_the_sequence() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let calls = seed(&mut setup);
    dialogs.push_delete_confirm_result(false);
    start(&mut setup, &["delete", "select-all"]);

    advance_pumped(&mut setup);
    assert!(
        !dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "削除のステップが確認ダイアログまで届いていない"
    );
    advance(&mut setup);

    assert!(setup.state.ui.command_sequence.is_none(), "列が残った");
    assert!(
        !selected_all(&calls),
        "キャンセルされた削除の後で全選択が走った"
    );
}

/// ジョブを起こしたステップは、その完了と再列挙を待ってから次へ進む。
#[test]
fn the_next_step_waits_for_the_job_and_the_relisting() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let _job_manager = setup.attach_job_manager_capturing();
    let calls = seed(&mut setup);
    let job = run_approved_delete(&mut setup, &dialogs);

    advance(&mut setup);
    assert!(
        !selected_all(&calls),
        "削除ジョブの完了前に次のステップが走った"
    );

    complete(&mut setup, job, Ok(()));
    if relisting(&setup) {
        advance(&mut setup);
        assert!(
            !selected_all(&calls),
            "再列挙の完了前に次のステップが走った"
        );
        finish_listings(&mut setup);
    }

    advance(&mut setup);
    assert!(
        selected_all(&calls),
        "落ち着いた後で次のステップが走っていない"
    );
    advance(&mut setup);
    assert!(
        setup.state.ui.command_sequence.is_none(),
        "最後のステップの後も列が残った"
    );
}

/// ステップのジョブが失敗・キャンセルされたら、残りのステップは走らせない。
#[test]
fn a_failed_or_cancelled_job_stops_the_remaining_steps() {
    for (result, desc) in [
        (Err(AppError::PathNotFound(r"C:\a.txt".into())), "失敗"),
        (Err(AppError::OperationCancelled), "キャンセル"),
    ] {
        let (mut setup, dialogs) = setup_with_dialogs();
        let _job_manager = setup.attach_job_manager_capturing();
        let calls = seed(&mut setup);
        let job = run_approved_delete(&mut setup, &dialogs);

        complete(&mut setup, job, result);
        finish_listings(&mut setup);
        advance(&mut setup);

        assert!(
            setup.state.ui.command_sequence.is_none(),
            "{desc}: 列が残った"
        );
        assert!(
            !selected_all(&calls),
            "{desc}: ジョブの後で次のステップが走った"
        );
    }
}

/// 名前を 1 つでも引けなければ、1 歩も始めない。
#[test]
fn an_unknown_step_name_rejects_the_whole_sequence() {
    let (mut setup, _) = setup_with_dialogs();
    let calls = seed(&mut setup);
    start(&mut setup, &["select-all", "no-such-command"]);
    assert!(setup.state.ui.command_sequence.is_none());
    advance(&mut setup);
    assert!(!selected_all(&calls), "引けない名前を含む列の先頭が走った");
}

/// 実行する直前に無効なステップ（対象の無い削除）は実行せずに止める。
#[test]
fn a_disabled_step_stops_before_running() {
    let (mut setup, dialogs) = setup_with_dialogs();
    start(&mut setup, &["delete"]);

    advance_pumped(&mut setup);

    assert!(setup.state.ui.command_sequence.is_none());
    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "無効なステップを実行した"
    );
}

/// 走っている列があれば、次の起動は拒む（列は 1 本だけ）。
#[test]
fn a_second_start_while_running_is_rejected() {
    let (mut setup, _) = setup_with_dialogs();
    seed(&mut setup);
    start(&mut setup, &["select-all"]);
    start(&mut setup, &["delete"]);
    let running = format!("{:?}", setup.state.ui.command_sequence);
    assert!(
        running.contains("select-all") && !running.contains("\"delete\""),
        "後から起動した列が先の列を置き換えた: {running}"
    );
}

/// `steps` を持つ登録は、ユーザーコマンドの入口（`run_entry`）から列として始まる。
#[test]
fn run_entry_starts_a_sequence_for_a_steps_entry() {
    let (mut setup, _) = setup_with_dialogs();
    let calls = seed(&mut setup);
    UserCommandController::run_entry(
        &mut setup.state,
        steps_entry(&["select-all"]),
        MacroTarget::ActivePane,
        null(),
    );
    assert!(setup.state.ui.command_sequence.is_some());
    advance(&mut setup);
    assert!(selected_all(&calls));
}
