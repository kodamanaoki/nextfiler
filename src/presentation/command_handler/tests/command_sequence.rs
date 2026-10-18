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
            subjects: None,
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

/// 裏で走っているジョブ（実物の削除・再列挙）が全部終わるまで待つ。
fn drain_jobs(setup: &TestSetup) {
    let jm = setup
        .state
        .services
        .job_manager
        .as_ref()
        .expect("ジョブマネージャーを据えてある");
    crate::tests::wait::until(|| jm.list_jobs().is_empty(), "裏のジョブの完了");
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

/// **ジョブの後で開いた確認**をキャンセルしても止める（PR #2662 レビュー P1）。
///
/// 条件付き削除（`delete-filtered`）は、走査ジョブ → 完了 → 削除確認の順に進む。ステップ全体で
/// 「ジョブが一度でも起きたか」を見ると、走査のぶんで起きた扱いになり、確認をキャンセルしても
/// 後続のステップ（通常の削除など）がキャンセルした対象へ進む。判定はモーダル 1 つの配送ごとに
/// 行う。
///
/// ステップの起点は、パレットからは選べない保存フィルターのポップアップ（足場では回せない）なので、
/// 1 歩目を走らせてから、そのステップの中で走査ジョブの投入と完了・確認の投函を製品と同じ関数で
/// 起こす。
#[test]
fn a_confirmation_cancelled_after_a_job_still_stops_the_sequence() {
    use crate::application::job_manager::FilteredDeleteScan;
    use crate::domain::file_system::TransferSource;
    use crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete;

    for (approve, desc) in [(false, "キャンセル"), (true, "承認")] {
        let (mut setup, dialogs) = setup_with_dialogs();
        let _job_manager = setup.attach_job_manager_capturing();
        let calls = seed(&mut setup);
        let count = |calls: &Calls| {
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == "select_all(true)")
                .count()
        };
        start(&mut setup, &["select-all", "select-all"]);
        advance(&mut setup);
        assert_eq!(count(&calls), 1, "{desc}: 1 歩目が走っていない");

        // 走査ジョブが投入されて成功した（汎用経路の記帳を通る）。
        let scan = JobId::from_raw(1_000_000);
        CommandSequenceController::on_job_submitted(&mut setup.state, scan);
        CommandSequenceController::on_job_complete(&mut setup.state, scan, &Ok(()));

        // 走査の完了で削除確認が投函され、利用者が答える。
        dialogs.push_delete_confirm_result(approve);
        let sources = TransferSource::all_from(
            vec![std::path::PathBuf::from(r"C:\test_dir\a.log")],
            vec!["a.log".to_string()],
            &(setup.fs.clone() as std::sync::Arc<dyn crate::domain::FileSystem>),
        );
        let pending = PendingFilteredDelete {
            collected: Arc::new(Mutex::new(FilteredDeleteScan {
                files: sources,
                unfinished_count: 0,
            })),
            filter_name: "cond".to_string(),
            query: "*.log".to_string(),
        };
        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::on_filtered_delete_scan_complete(s, w, pending)
        });
        assert!(
            !dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "{desc}: 削除確認が出ていない"
        );

        drain_jobs(&setup);
        finish_listings(&mut setup);
        if approve {
            // 承認した削除のジョブを完了させる。
            for job in CommandSequenceController::awaited_jobs_for_test(&setup.state) {
                complete(&mut setup, job, Ok(()));
            }
            drain_jobs(&setup);
            finish_listings(&mut setup);
            advance(&mut setup);
            assert_eq!(
                count(&calls),
                2,
                "{desc}: 確認の後でジョブが起きたのに止まった"
            );
        } else {
            advance(&mut setup);
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: 列が残った"
            );
            assert_eq!(
                count(&calls),
                1,
                "{desc}: ジョブの後の確認をキャンセルしたのに次のステップが走った"
            );
        }
    }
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
    // 手で組んだ完了通知とは別に、実物の削除ジョブと再列挙ジョブが裏で走っている。
    // ステップの開始後に採番されたジョブが残っている間は待つ（それ自体が守る挙動）ので、
    // 終わるのを待ってから見直す。
    drain_jobs(&setup);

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

/// 走っている列があるときの起動は、新しい列を始めずに**走っている列を止める**。待ちが
/// 解けない列を利用者が外す唯一の手段で、止めないと以後どの steps 登録も起動できない。
#[test]
fn a_second_start_stops_the_running_sequence_without_starting_another() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let calls = seed(&mut setup);
    start(&mut setup, &["select-all"]);
    start(&mut setup, &["delete"]);
    assert!(
        setup.state.ui.command_sequence.is_none(),
        "走っている列が残った、または後の列が始まった"
    );

    advance_pumped(&mut setup);
    assert!(!selected_all(&calls), "止めた列のステップが走った");
    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "止めるための起動が新しい列を始めた"
    );
}

/// 完了を止めておけるジョブ。`release` を受け取るまで戻らない。
struct HeldJob(std::sync::mpsc::Receiver<()>);

impl crate::application::job_manager::FileJob for HeldJob {
    fn op_type(&self) -> usize {
        file_op::RESOLVE_DUPLICATE_NAME
    }

    fn execute(&self, _ctx: &crate::application::job_manager::JobContext) -> Result<(), AppError> {
        let _ = self.0.recv();
        Ok(())
    }

    fn lane(&self) -> crate::application::job_manager::JobLane {
        crate::application::job_manager::JobLane::Concurrent
    }

    fn log_subjects(&self) -> Option<crate::application::operation_log::OperationSubjects> {
        None
    }
}

/// **汎用経路の記帳を通らないジョブ**（結果を専用メッセージで運ぶ `Dedicated`）も、ステップの
/// 開始後に採番されたものは完了まで待つ（セルフレビュー high）。`duplicate` は複製名の解決を
/// 済ませてから複製を投入するので、解決中に次のステップへ進むと、まだ複製していない元を
/// 次のステップ（削除など）が触る。
#[test]
fn the_next_step_waits_for_a_job_outside_the_ledger() {
    let (mut setup, _) = setup_with_dialogs();
    let (notifier, _rx) = setup.attach_job_manager_capturing();
    let calls = seed(&mut setup);
    let count = |calls: &Calls| {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "select_all(true)")
            .count()
    };
    start(&mut setup, &["select-all", "select-all"]);
    advance(&mut setup);
    assert_eq!(count(&calls), 1, "1 歩目が走っていない");

    // 1 歩目が `Dedicated` のジョブを投げた形を作る（`duplicate` の名前解決と同じ経路）。
    let (release, held) = std::sync::mpsc::channel();
    setup
        .state
        .services
        .job_manager
        .as_ref()
        .expect("ジョブマネージャーを据えてある")
        .submit_for_test(Box::new(HeldJob(held)));
    advance(&mut setup);
    assert_eq!(
        count(&calls),
        1,
        "記帳を通らないジョブの完了前に 2 歩目が走った"
    );

    release.send(()).unwrap();
    notifier.wait_for_completion(file_op::RESOLVE_DUPLICATE_NAME);
    advance(&mut setup);
    assert_eq!(count(&calls), 2, "ジョブの完了後に 2 歩目が走っていない");
}

/// 複製数を指定した複製（#2677）は、名前入力を確定すると連番の名前解決を**汎用経路の記帳を
/// 通らずに**投入する。それを列へ知らせないと、確定したのに配送の前後で何も起きていない
/// ように見え、キャンセル扱いで後続のステップが止まる（PR #2693 レビュー P2）。対照として、
/// 名前入力を閉じたときは従来どおり止まること。
///
/// ステップの起点は 1 歩目（`select-all`）にして、そのステップの中で名前解決の結果の配送を
/// 製品と同じ関数で起こす（`a_confirmation_cancelled_after_a_job_still_stops_the_sequence` と同じ形）。
#[test]
fn a_duplicate_series_confirmed_in_a_step_continues_the_sequence() {
    for (confirm, desc) in [(true, "複製数 3 で確定"), (false, "名前入力を閉じた")] {
        let (mut setup, dialogs) = setup_with_dialogs();
        let (notifier, _rx) = setup.attach_job_manager_capturing();
        let calls = seed(&mut setup);
        let count = |calls: &Calls| {
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| *c == "select_all(true)")
                .count()
        };
        start(&mut setup, &["select-all", "select-all"]);
        advance(&mut setup);
        assert_eq!(count(&calls), 1, "{desc}: 1 歩目が走っていない");

        dialogs.push_input_result(confirm.then(|| "a~1.txt".to_string()));
        dialogs
            .duplicate_count_results
            .lock()
            .unwrap()
            .push_back("3".to_string());
        let job_id = JobId::from_raw(1_000_000);
        setup.state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = crate::application::job_manager::DuplicateNameResolvedPayload {
            job_id,
            pane_index: 0,
            view_id: setup.state.ui.pane_manager.panes[0].active_tab().view_id,
            items: vec![crate::application::job_manager::DuplicateItem {
                source: std::path::PathBuf::from("C:\\a.txt"),
                display_name: "a.txt".to_string(),
                new_name: "a~1.txt".to_string(),
                dest_dir: VirtualPath::from_physical(std::path::PathBuf::from("C:\\")),
            }],
            fs: setup.fs.clone(),
            approved_listing: None,
        };
        with_modal_pump(&mut setup.state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });
        assert_eq!(
            dialogs.input_calls.lock().unwrap().len(),
            1,
            "{desc}: 名前入力が開いていない"
        );

        if confirm {
            notifier.wait_for_completion(file_op::RESOLVE_DUPLICATE_NAME);
            drain_jobs(&setup);
            finish_listings(&mut setup);
            advance(&mut setup);
            assert_eq!(
                count(&calls),
                2,
                "{desc}: 確定して連番の解決を起こしたのに止まった"
            );
        } else {
            advance(&mut setup);
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: 列が残った"
            );
            assert_eq!(count(&calls), 1, "{desc}: 閉じたのに次のステップが走った");
        }
    }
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
