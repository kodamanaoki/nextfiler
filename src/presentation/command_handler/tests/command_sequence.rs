//! Tests that run a sequence of built-in commands (#1536) from its entry point.
//!
//! The sequence is run from the entry points (`CommandSequenceController::start` / `run_entry`) and
//! executes its steps through the same route as the product. The review
//! (`AdvanceCommandSequence`) is posted but never dispatched in tests, so `advance` is called
//! directly in place of the dispatch.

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

/// A `TestSetup` with a mock installed that answers the delete confirmation.
fn setup_with_dialogs() -> (TestSetup, Arc<MockDialogService>) {
    let mut setup = TestSetup::new();
    let dialogs = Arc::new(MockDialogService::new());
    setup.state.services.dialog_service = dialogs.clone();
    (setup, dialogs)
}

/// Puts 2 items in the listing and places the cursor on the first. Returns the call record used to
/// see whether select-all ran.
///
/// If a job manager is installed (`attach_job_manager_*`), call this **after** that — the
/// re-enumeration at install time can replace the listing.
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

/// Advances the delete step of `["delete", "select-all"]` through the approval of the confirmation
/// and returns the id of the delete job being waited on.
fn run_approved_delete(setup: &mut TestSetup, dialogs: &MockDialogService) -> JobId {
    dialogs.push_delete_confirm_result(true);
    start(setup, &["delete", "select-all"]);
    advance_pumped(setup);
    let jobs = CommandSequenceController::awaited_jobs_for_test(&setup.state);
    assert_eq!(
        jobs.len(),
        1,
        "the approved delete is not being waited on as a job"
    );
    jobs[0]
}

/// Calls the dispatch target of the completion notification (`FileOpComplete`) with the same
/// function as the product.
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

/// Waits until all jobs running in the background (the real delete and re-enumeration) finish.
fn drain_jobs(setup: &TestSetup) {
    let jm = setup
        .state
        .services
        .job_manager
        .as_ref()
        .expect("a job manager is installed");
    crate::tests::wait::until(|| jm.list_jobs().is_empty(), "background jobs completed");
}

/// Clears the enumerating mark in place of the re-enumeration completion (`ListDirComplete`).
fn finish_listings(setup: &mut TestSetup) {
    for pane in &mut setup.state.ui.pane_manager.panes {
        pane.active_tab_mut().in_flight_listing = None;
    }
}

/// **Rule ①**: if a step that opened a modal (the delete confirmation) closes it without starting a
/// job, the sequence stops. Moving on to the next step after a canceled delete would, with
/// `["copy", "delete"]`, delete the source even though the destination was never chosen.
#[test]
fn a_modal_closed_without_a_job_stops_the_sequence() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let calls = seed(&mut setup);
    dialogs.push_delete_confirm_result(false);
    start(&mut setup, &["delete", "select-all"]);

    advance_pumped(&mut setup);
    assert!(
        !dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "the delete step did not reach the confirmation dialog"
    );
    advance(&mut setup);

    assert!(
        setup.state.ui.command_sequence.is_none(),
        "the sequence remained"
    );
    assert!(
        !selected_all(&calls),
        "select-all ran after the canceled delete"
    );
}

/// Canceling **a confirmation opened after a job** also stops the sequence (PR #2662 review P1).
///
/// The conditional delete (`delete-filtered`) proceeds in the order scan job → completion → delete
/// confirmation. If "did a job ever start" were looked at for the whole step, the scan would
/// count as having started one, and even when the confirmation is canceled the following steps
/// (such as a plain delete) would proceed onto the canceled target. The check is made per
/// dispatch of each modal.
///
/// The origin of the step is the saved-filter popup, which cannot be chosen from the palette (the
/// scaffold cannot drive it), so the first step is run and then, within that step, the submission
/// of the scan job and the posting of its completion and of the confirmation are triggered with
/// the same functions as the product.
#[test]
fn a_confirmation_cancelled_after_a_job_still_stops_the_sequence() {
    use crate::application::job_manager::FilteredDeleteScan;
    use crate::domain::file_system::TransferSource;
    use crate::presentation::windows::window_state::file_operation_controller::PendingFilteredDelete;

    for (approve, desc) in [(false, "cancel"), (true, "approve")] {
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
        assert_eq!(count(&calls), 1, "{desc}: the first step did not run");

        // The scan job was submitted and succeeded (it goes through the bookkeeping of the generic
        // route).
        let scan = JobId::from_raw(1_000_000);
        CommandSequenceController::on_job_submitted(&mut setup.state, scan);
        CommandSequenceController::on_job_complete(&mut setup.state, scan, &Ok(()));

        // The delete confirmation is posted on completion of the scan, and the user answers it.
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
            "{desc}: the delete confirmation did not appear"
        );

        drain_jobs(&setup);
        finish_listings(&mut setup);
        if approve {
            // Complete the job of the approved delete.
            for job in CommandSequenceController::awaited_jobs_for_test(&setup.state) {
                complete(&mut setup, job, Ok(()));
            }
            drain_jobs(&setup);
            finish_listings(&mut setup);
            advance(&mut setup);
            assert_eq!(
                count(&calls),
                2,
                "{desc}: stopped although a job started after the confirmation"
            );
        } else {
            advance(&mut setup);
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: the sequence remained"
            );
            assert_eq!(
                count(&calls),
                1,
                "{desc}: the next step ran although the confirmation after the job was canceled"
            );
        }
    }
}

/// A step that the shell carries out inside the delivery (emptying the Recycle Bin, #3047) moves
/// on only when something actually changed, and stops on a cancel of the shell's confirmation.
///
/// Since #3047 the shell's Recycle Bin operations are posted, so the step is a modal delivery that
/// starts no job. Read by the rule for closed dialogs alone, a successful emptying would stop the
/// sequence; the delivery must report what it did. Conversely, the cancel must still stop it —
/// before #3047 the step ran synchronously and the next step ran even after a cancel.
#[test]
fn a_recycle_bin_step_moves_on_only_when_the_shell_changed_something() {
    use crate::tests::mocks::{CallLog, MockFileSystem};

    // (the mock's state, whether the sequence must move on, description)
    for (bin, moves_on, desc) in [
        ("full", true, "emptied"),
        ("cancel", false, "cancelled"),
        ("empty", true, "already empty (nothing was asked)"),
    ] {
        let mut setup = TestSetup::new();
        let calls = seed(&mut setup);
        let shell = MockFileSystem::new(vec![]).shell_actionable();
        let shell = Arc::new(match bin {
            "cancel" => shell.shell_delete_cancelled(),
            "empty" => shell.shell_bin_already_empty(),
            _ => shell,
        });
        setup.state.services.shell_fs = shell.clone();
        start(&mut setup, &["empty-recycle-bin", "select-all"]);

        advance_pumped(&mut setup);
        assert!(
            shell.get_calls().contains(&CallLog::EmptyRecycleBin),
            "{desc}: the step did not reach the shell"
        );
        advance(&mut setup);

        if !moves_on {
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: the sequence remained after the shell's confirmation was canceled"
            );
            assert!(!selected_all(&calls), "{desc}: the next step ran");
        } else {
            assert!(
                selected_all(&calls),
                "{desc}: the sequence stopped although nothing was cancelled"
            );
        }
    }
}

/// A Recycle Bin step delivered while another Recycle Bin operation's shell dialog is open is
/// refused without reaching the shell, and **the sequence stops there**, as on a cancel (#3092).
///
/// **Fails when**: the refused delivery reports itself accomplished (the next step runs on a
/// step that did nothing), or the refusal still calls the shell.
#[test]
fn a_recycle_bin_step_refused_during_another_shell_dialog_stops_the_sequence() {
    use crate::presentation::windows::window_state::FileOperationController;
    use crate::tests::mocks::{CallLog, MockFileSystem};

    let mut setup = TestSetup::new();
    let calls = seed(&mut setup);
    let shell = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
    setup.state.services.shell_fs = shell.clone();
    let _other_dialog = FileOperationController::hold_recycle_bin_shell_mark_for_test();
    start(&mut setup, &["empty-recycle-bin", "select-all"]);

    advance_pumped(&mut setup);
    advance(&mut setup);

    assert!(
        !shell.get_calls().contains(&CallLog::EmptyRecycleBin),
        "the refused step reached the shell"
    );
    assert!(
        setup.state.ui.command_sequence.is_none(),
        "the sequence remained after its Recycle Bin step was refused"
    );
    assert!(!selected_all(&calls), "the next step ran after the refusal");
}

/// When the window is closed inside the shell's dialog of a sequence step, **the delivery exit
/// must not write to the sequence** (#3047).
///
/// The exit that reports a counted modal's delivery (`on_counted_modal_delivered`) used the
/// `WindowState` pointer read when the message entered `wnd_proc`. `WM_DESTROY` inside the shell's
/// nested message loop frees that state, so writing the reason to stop through it was the same
/// heap corruption as the crash itself. The exit must take the state again and, finding none, not
/// touch it. Here the state is only made unreachable (the scaffold's view), so a write through the
/// stale pointer shows as a raised reason to stop.
#[test]
fn a_window_closed_inside_a_steps_shell_dialog_leaves_the_sequence_untouched() {
    use crate::tests::mocks::{CallLog, MockFileSystem};
    use crate::tests::modal_pump::simulate_window_destroyed;

    let mut setup = TestSetup::new();
    let _calls = seed(&mut setup);
    let shell = Arc::new(
        MockFileSystem::new(vec![])
            .shell_actionable()
            .shell_delete_cancelled()
            .on_shell_dialog(simulate_window_destroyed),
    );
    setup.state.services.shell_fs = shell.clone();
    start(&mut setup, &["empty-recycle-bin", "select-all"]);

    advance_pumped(&mut setup);

    assert!(
        shell.get_calls().contains(&CallLog::EmptyRecycleBin),
        "the step did not reach the shell"
    );
    assert!(
        !CommandSequenceController::halted_for_test(&setup.state),
        "the delivery exit wrote to the sequence after the window was gone (through the pointer \
         read before the state was freed)"
    );
}

/// An `execute` step moves on once the shell took the item, and stops when the security warning
/// is cancelled (#3073).
///
/// Since #3073 the hand-over to the shell is posted (the security warning of a file with the Mark
/// of the Web is a nested message loop), so the step is a modal delivery that starts no job. Read
/// by the rule for closed dialogs alone, every `execute` step would stop the sequence; the
/// delivery must report that it handed the item over. A cancel at the warning opened nothing, so
/// it stops, like a cancel of the shell's Recycle Bin confirmation (#3047). Any other failure is
/// not shown to the user, so stopping on it would come with "Stopped after the execute dialog"
/// for a dialog nobody saw; it moves on, as it did before #3073.
#[test]
fn an_execute_step_moves_on_unless_the_warning_was_cancelled() {
    use crate::tests::mocks::{CallLog, MockFileSystem};

    /// (the error the shell returns, whether the sequence must move on, description)
    type Case = (Option<fn() -> AppError>, bool, &'static str);

    let cases: [Case; 3] = [
        (None, true, "launched"),
        (
            Some(|| AppError::OperationCancelled),
            false,
            "cancelled at the security warning",
        ),
        (
            Some(|| AppError::PathNotFound("C:\\a.txt".to_string())),
            true,
            "failed without a dialog",
        ),
    ];
    for (error, moves_on, desc) in cases {
        let mut setup = TestSetup::new();
        let calls = seed(&mut setup);
        let shell = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        if let Some(make) = error {
            shell
                .execute_errors
                .lock()
                .unwrap()
                .insert(std::path::PathBuf::from("C:\\a.txt"), make);
        }
        setup.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(shell.clone());
        start(&mut setup, &["execute", "select-all"]);

        advance_pumped(&mut setup);
        assert!(
            shell
                .get_calls()
                .contains(&CallLog::Execute(std::path::PathBuf::from("C:\\a.txt"))),
            "{desc}: the step did not reach the shell: {:?}",
            shell.get_calls()
        );
        advance(&mut setup);

        if moves_on {
            assert!(
                selected_all(&calls),
                "{desc}: the sequence stopped although nothing was cancelled"
            );
        } else {
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: the sequence remained after the warning was cancelled"
            );
            assert!(!selected_all(&calls), "{desc}: the next step ran");
        }
    }
}

/// An `information` step moves on once the property sheet opened, and stops when it failed to
/// (#3170).
///
/// Since #3170 the *Properties* verb is posted like `execute` (the shell dispatches posted
/// messages during the call), so the step is a modal delivery that starts no job, and read by the
/// rule for closed dialogs alone it would stop the sequence even when the sheet opened. A failure
/// stops it through the delivery of its error notification (a counted modal that starts nothing),
/// as it did before #3170 when the call was synchronous.
#[test]
fn an_information_step_moves_on_unless_the_sheet_failed() {
    use crate::tests::mocks::{CallLog, MockFileSystem};

    for fails in [false, true] {
        let desc = if fails { "failed" } else { "opened" };
        let mut setup = TestSetup::new();
        let calls = seed(&mut setup);
        let shell = Arc::new(MockFileSystem::new(vec!["C:\\"]).shell_actionable());
        if fails {
            shell.set_error(
                std::path::PathBuf::from("C:\\a.txt"),
                "ShellExecuteExW failed".to_string(),
            );
        }
        setup.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(shell.clone());
        start(&mut setup, &["information", "select-all"]);

        advance_pumped(&mut setup);
        assert!(
            shell
                .get_calls()
                .contains(&CallLog::ShowProperties(std::path::PathBuf::from(
                    "C:\\a.txt"
                ))),
            "{desc}: the step did not reach the shell: {:?}",
            shell.get_calls()
        );
        advance(&mut setup);

        if fails {
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: the sequence remained after the property sheet failed"
            );
            assert!(!selected_all(&calls), "{desc}: the next step ran");
        } else {
            assert!(
                selected_all(&calls),
                "{desc}: the sequence stopped although the property sheet opened"
            );
        }
    }
}

/// When the window is closed inside the security warning of an `execute` or `edit` step, the
/// delivery must not write to the sequence (#3073) — the counterpart of
/// [`a_window_closed_inside_a_steps_shell_dialog_leaves_the_sequence_untouched`]. Reporting the
/// step as done is the follow-up of both; it must not run once the window is gone.
#[test]
fn a_window_closed_inside_a_launch_steps_warning_leaves_the_sequence_untouched() {
    use crate::tests::mocks::{CallLog, MockFileSystem};
    use crate::tests::modal_pump::simulate_window_destroyed;

    // `information` since #3170: no warning, but the shell dispatches posted messages during it.
    for step in ["execute", "edit", "information"] {
        let mut setup = TestSetup::new();
        let calls = seed(&mut setup);
        let shell = Arc::new(
            MockFileSystem::new(vec!["C:\\"])
                .shell_actionable()
                .on_shell_dialog(simulate_window_destroyed),
        );
        setup.state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(shell.clone());
        start(&mut setup, &[step, "select-all"]);

        advance_pumped(&mut setup);

        let path = std::path::PathBuf::from("C:\\a.txt");
        let reached = match step {
            "execute" => CallLog::Execute(path),
            "edit" => CallLog::Edit(path),
            _ => CallLog::ShowProperties(path),
        };
        assert!(
            shell.get_calls().contains(&reached),
            "{step}: the step did not reach the shell: {:?}",
            shell.get_calls()
        );
        assert!(
            !CommandSequenceController::halted_for_test(&setup.state),
            "{step}: the delivery exit wrote to the sequence after the window was gone"
        );
        assert!(
            !CommandSequenceController::accomplished_for_test(&setup.state),
            "{step}: the delivery reported the step as done after the window was gone (the \
             follow-up ran on the freed state)"
        );
        assert!(
            !selected_all(&calls),
            "{step}: the next step ran inside the delivery"
        );
    }
}

/// A step that started a job waits for its completion and the re-enumeration before moving on to
/// the next.
#[test]
fn the_next_step_waits_for_the_job_and_the_relisting() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let _job_manager = setup.attach_job_manager_capturing();
    let calls = seed(&mut setup);
    let job = run_approved_delete(&mut setup, &dialogs);

    advance(&mut setup);
    assert!(
        !selected_all(&calls),
        "the next step ran before the delete job completed"
    );

    complete(&mut setup, job, Ok(()));
    if relisting(&setup) {
        advance(&mut setup);
        assert!(
            !selected_all(&calls),
            "the next step ran before the re-enumeration completed"
        );
        finish_listings(&mut setup);
    }
    // Apart from the hand-built completion notification, the real delete job and re-enumeration job
    // are running in the background. The sequence waits while a job numbered after the start of the
    // step remains (that behavior is itself what is being protected), so wait for them to finish
    // before the review.
    drain_jobs(&setup);

    advance(&mut setup);
    assert!(
        selected_all(&calls),
        "the next step did not run after everything settled"
    );
    advance(&mut setup);
    assert!(
        setup.state.ui.command_sequence.is_none(),
        "the sequence remained after the last step"
    );
}

/// If the job of a step fails or is canceled, the remaining steps are not run.
#[test]
fn a_failed_or_cancelled_job_stops_the_remaining_steps() {
    for (result, desc) in [
        (Err(AppError::PathNotFound(r"C:\a.txt".into())), "failure"),
        (Err(AppError::OperationCancelled), "cancel"),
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
            "{desc}: the sequence remained"
        );
        assert!(
            !selected_all(&calls),
            "{desc}: the next step ran after the job"
        );
    }
}

/// If even one name cannot be looked up, not a single step is started.
#[test]
fn an_unknown_step_name_rejects_the_whole_sequence() {
    let (mut setup, _) = setup_with_dialogs();
    let calls = seed(&mut setup);
    start(&mut setup, &["select-all", "no-such-command"]);
    assert!(setup.state.ui.command_sequence.is_none());
    advance(&mut setup);
    assert!(
        !selected_all(&calls),
        "the head of a sequence containing an unknown name ran"
    );
}

/// A step that is disabled just before it would run (a delete with no target) is not run; the
/// sequence stops.
#[test]
fn a_disabled_step_stops_before_running() {
    let (mut setup, dialogs) = setup_with_dialogs();
    start(&mut setup, &["delete"]);

    advance_pumped(&mut setup);

    assert!(setup.state.ui.command_sequence.is_none());
    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "a disabled step was run"
    );
}

/// A start while a sequence is running does not begin a new one but **stops the running one**.
/// It is the only way for the user to remove a sequence whose wait never resolves; without it no
/// steps entry could be started afterwards.
#[test]
fn a_second_start_stops_the_running_sequence_without_starting_another() {
    let (mut setup, dialogs) = setup_with_dialogs();
    let calls = seed(&mut setup);
    start(&mut setup, &["select-all"]);
    start(&mut setup, &["delete"]);
    assert!(
        setup.state.ui.command_sequence.is_none(),
        "the running sequence remained, or a later one started"
    );

    advance_pumped(&mut setup);
    assert!(!selected_all(&calls), "a step of the stopped sequence ran");
    assert!(
        dialogs.delete_confirm_names.lock().unwrap().is_empty(),
        "the start that stops the sequence began a new one"
    );
}

/// A job whose completion can be held back. It does not return until `release` is received.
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

/// **A job that does not go through the bookkeeping of the generic route** (`Dedicated`, which
/// carries its result in a dedicated message) is also waited for until completion if it was
/// numbered after the start of the step (self-review high). `duplicate` finishes resolving the
/// duplicate name before it submits the duplication, so moving on to the next step during the
/// resolution would let that step (a delete, for example) touch a source that has not been
/// duplicated yet.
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
    assert_eq!(count(&calls), 1, "the first step did not run");

    // Build the situation where the first step submitted a `Dedicated` job (the same route as the
    // name resolution of `duplicate`).
    let (release, held) = std::sync::mpsc::channel();
    setup
        .state
        .services
        .job_manager
        .as_ref()
        .expect("a job manager is installed")
        .submit_for_test(Box::new(HeldJob(held)));
    advance(&mut setup);
    assert_eq!(
        count(&calls),
        1,
        "the second step ran before the job outside the bookkeeping completed"
    );

    release.send(()).unwrap();
    notifier.wait_for_completion(file_op::RESOLVE_DUPLICATE_NAME);
    advance(&mut setup);
    assert_eq!(
        count(&calls),
        2,
        "the second step did not run after the job completed"
    );
}

/// When a duplicate with a specified count (#2677) confirms the name input, it submits the
/// counter-based name resolution **without going through the bookkeeping of the generic route**.
/// If the sequence is not told about it, nothing appears to have happened before and after the
/// dispatch even though the input was confirmed, and the following steps stop as if canceled
/// (PR #2693 review P2). As a control, closing the name input still stops the sequence as before.
///
/// The origin of the step is the first step (`select-all`), and within that step the dispatch of
/// the name-resolution result is triggered with the same function as the product (the same form as
/// `a_confirmation_cancelled_after_a_job_still_stops_the_sequence`).
#[test]
fn a_duplicate_series_confirmed_in_a_step_continues_the_sequence() {
    for (confirm, desc) in [(true, "count 3 confirmed"), (false, "name input closed")] {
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
        assert_eq!(count(&calls), 1, "{desc}: the first step did not run");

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
            "{desc}: the name input did not open"
        );

        if confirm {
            notifier.wait_for_completion(file_op::RESOLVE_DUPLICATE_NAME);
            drain_jobs(&setup);
            finish_listings(&mut setup);
            advance(&mut setup);
            assert_eq!(
                count(&calls),
                2,
                "{desc}: stopped although the confirmation started the counter resolution"
            );
        } else {
            advance(&mut setup);
            assert!(
                setup.state.ui.command_sequence.is_none(),
                "{desc}: the sequence remained"
            );
            assert_eq!(
                count(&calls),
                1,
                "{desc}: the next step ran although the input was closed"
            );
        }
    }
}

/// An entry with `steps` starts as a sequence from the user-command entry point (`run_entry`).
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
