//! Runs a sequence of built-in commands in order (#1536).
//!
//! An entry in `[[user_commands]]` written with `steps = ["select-all", "clipboard-copy"]` does not
//! start an external process; it runs the listed built-in commands one at a time, **after the
//! previous step has settled**.
//!
//! # How "settled" is measured
//!
//! A built-in command can be called synchronously through `CommandHandler::handle`, but the return
//! value is always the same, and at the moment it returns there is no telling what happened (it
//! finished synchronously, it submitted a job, it posted a modal, the gatekeeper did nothing). So
//! the contents of the command are not classified; instead **what happened is counted from the
//! outside**:
//!
//! | What is waited for | Where it is counted |
//! | :--- | :--- |
//! | Jobs numbered after the step started (any kind) | `JobManager::has_pending_since` (the `next_job_id` at the start is the marker) |
//! | The outcome of a generic-route job | Submission: `FileOperationController::record_job_submission` / completion: `handle_file_op_complete` |
//! | Modals and popups | Posting: `try_post_app_message` / the delivery exit: the end of `app_messages::handle` |
//! | The list's re-listing taking effect | `in_flight_listing` of each pane (waits through the re-listing after a copy, so the next step does not act on a stale list) |
//!
//! Jobs are counted regardless of kind because some commands **insert a stage that carries its
//! result in a dedicated message before the job** (`duplicate` finishes resolving the duplicate
//! name with `RESOLVE_DUPLICATE_NAME` and only then submits the duplication). That stage does not
//! pass through the UI-side bookkeeping, so looking only at the generic route's bookkeeping makes
//! it look as if nothing is happening, and the next step runs while the name is still being
//! resolved (self-review, high). The removal from the registry comes before the completion
//! notification, so by the time it is empty the result message has also been posted, i.e. whatever
//! continuation that delivery produced (a modal, the main job) has been counted after the delivery.
//!
//! When everything is empty, the step has settled. The re-check is done **by posting**
//! ([`AppMessage::AdvanceCommandSequence`]) — every point where it is known to have settled is in
//! the middle of some other processing, so running the next command there would run ahead of the
//! rest of the completion handling.
//!
//! # Stop conditions
//!
//! - A job failed or was canceled
//! - Just before running it, the step is disabled in the current context (`Command::enabled`)
//! - **A modal closed during its delivery without causing a job or a next modal** — treated as a
//!   cancel. This rule structurally prevents the accident of closing the destination dialog of
//!   `["copy", "delete"]` and still proceeding to the delete, and it stops even after a modal that
//!   completes synchronously on OK (a pattern mark, etc.). The delivery target does not return
//!   OK/Cancel (it cannot be told apart without reworking more than 100 arms), so when in doubt it
//!   falls to the side of stopping.
//!
//!   The judgment is made **per delivery of one modal** (the number of job submissions and the
//!   counted number of posts are compared before and after the delivery). If it looked at "did a
//!   job ever occur" over the whole step, then canceling a confirmation that opens **after** a scan
//!   job (conditional delete `delete-filtered`: scan → completion → delete confirmation) would
//!   still count as something having happened because of the scan, and the following steps would
//!   proceed on the target that was canceled (PR #2662 review, P1). A delivery during which the
//!   next modal was posted (choosing a destination → the confirmation before the operation) has a
//!   continuation, so it does not stop, and the same judgment is made on the delivery of that next
//!   modal. A delivery during which a **continuation job that carries its result in a dedicated
//!   message** was started (resolving the name of a duplicate with a specified number of copies →
//!   duplicate, #2677) also has a continuation and does not stop — that job does not pass through
//!   the generic route's bookkeeping, so the submitting side tells this module through
//!   [`CommandSequenceController::on_continuation_submitted`]. Waiting for the job itself belongs
//!   to `has_pending_since`, and the main job is counted from the generic route when the result is
//!   delivered.
//! - While a sequence is running, the same steps entry was started again — **no new sequence is
//!   started; the running one is stopped**. When the wait cannot be resolved (re-listing of a slow
//!   location, etc.), this is the user's only means of dropping the sequence.
//!
//! [`AppMessage::AdvanceCommandSequence`]: crate::presentation::windows::main_window::app_message::AppMessage::AdvanceCommandSequence

use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

use crate::application::job_manager::JobId;
use crate::domain::config::UserCommandConfig;
use crate::domain::error::AppError;
use crate::presentation::command_registry::Command;
use crate::presentation::windows::window_state::WindowState;

/// How the modals a sequence waits for are counted (#1536).
///
/// Posting (`try_post_app_message`) and the delivery exit do not hold a `WindowState`, so the count
/// is kept in a thread-local of the UI thread, **per window**. Multiple windows (#798) ride on the
/// same UI thread and a modal blocks only its owner window, so counting a dialog opened in another
/// window would stop that window's sequence (a dialog without a job = treated as a cancel) or make
/// it wait forever (self-review, medium).
///
/// **Only posts to the window where the sequence is running are counted** — if posts from a
/// background thread or from outside a sequence were counted too, the decrement on delivery would
/// cancel out the share of the modal the sequence is waiting for. Whether a post was counted rides
/// on the post as a mark (`WPARAM_COUNTED_MODAL`), and the delivery exit decrements only the ones
/// with the mark.
pub mod modal_track {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use windows::Win32::Foundation::HWND;

    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub(super) struct Snapshot {
        /// The number posted whose delivery has not yet returned.
        pub pending: usize,
        /// The total number of posts counted since the sequence started (never decreases). It is
        /// compared before and after a delivery to see whether the next modal was posted during
        /// that delivery.
        pub posted: usize,
    }

    thread_local! {
        /// The count per window where a sequence is running. The key is the window handle value.
        /// A window without a sequence is not in it.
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

    /// Called just before posting. If this post is to be counted, advances the count and returns
    /// `true` (the caller attaches the mark).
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

    /// The delivery of a marked post returned (or the post failed).
    pub fn note_delivered(window: HWND) {
        update(window, |s| s.pending = s.pending.saturating_sub(1));
    }

    pub(super) fn snapshot(window: HWND) -> Snapshot {
        TRACK.with(|t| t.borrow().get(&key(window)).copied().unwrap_or_default())
    }

    /// A tag for counting posts to that window only while a sequence is running. The sequence
    /// ([`CommandSequence`](super::CommandSequence)) holds it; dropping it stops the counting and
    /// discards the count — it comes off through any of the routes that remove a sequence
    /// (completion, abort, window destruction).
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

/// A running sequence of built-in commands (#1536). Kept in `WindowState::ui.command_sequence`.
pub struct CommandSequence {
    /// The resolved steps. Everything is resolved at startup before it begins (so there is no
    /// case of stopping midway because a name cannot be looked up).
    steps: Vec<&'static Command>,
    /// The position of the next step to run.
    next: usize,
    /// The wait for the step that was run. `None` until the first step runs.
    current: Option<StepWatch>,
    /// A re-check has been posted and not yet received. This avoids posting many times in a row.
    check_posted: bool,
    _running: modal_track::Running,
}

impl std::fmt::Debug for CommandSequence {
    // `Command` holds function pointers and has no `Debug`, so only the names are printed.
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

/// The wait for one step that was run.
#[derive(Debug, Default)]
struct StepWatch {
    /// The position in `steps` (so the toast can show the name).
    index: usize,
    /// The `next_job_id` just before the step started. While a job numbered from this onward
    /// remains, it waits. `None` if there is no job manager (nothing to count).
    first_job: Option<JobId>,
    /// Jobs submitted through the generic route and not yet complete (to note their outcomes).
    jobs: HashSet<JobId>,
    /// The sum of the number of jobs submitted through the generic route and the number of
    /// continuation jobs ([`CommandSequenceController::on_continuation_submitted`]) (never
    /// decreases). It is compared before and after a modal's delivery to see whether that delivery
    /// caused a job.
    submissions: usize,
    /// The reason to stop, if one has been decided.
    halt: Option<Halt>,
}

/// The reason a sequence is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    /// The step's job failed.
    Failed,
    /// The step's job was canceled.
    Cancelled,
    /// The modal the step opened closed without causing a job or a next modal (treated as a
    /// cancel).
    DialogClosed,
    /// The step just before running was disabled in the current context.
    Disabled,
}

/// What to do with the current step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Not settled yet.
    Wait,
    /// Settled. On to the next step (or finish the sequence if there is none).
    Next,
    /// Stop the sequence.
    Halt(Halt),
}

/// The state visible from outside the step at the time of a re-check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Outside {
    modal: modal_track::Snapshot,
    /// A job numbered after the step started remains.
    jobs_pending: bool,
    /// Some pane has not yet reflected the result of loading its list.
    listing_in_flight: bool,
}

/// Decides what to do next from the step's wait and the outside state (a pure function).
///
/// **The reason to stop is looked at before the wait.** If a job failed, it may stop without
/// waiting for the remaining jobs or for the modal that shows the error — stopping only keeps the
/// following steps from running; it does not touch what is already running.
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

/// The value noted before the delivery of one modal
/// ([`CommandSequenceController::on_counted_modal_opening`]). If it is the same after the delivery,
/// that delivery caused neither a job nor a next modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryMark {
    submissions: usize,
    posted: usize,
}

/// Starting and advancing a sequence of built-in commands (#1536).
pub struct CommandSequenceController;

impl CommandSequenceController {
    /// Starts the sequence of an entry. If not all the names can be resolved, it does not take a
    /// single step.
    ///
    /// **If a sequence is running, no new sequence is started; the running one is stopped** (see
    /// the module comment).
    ///
    /// The first step is also run **after posting**. This is in the middle of the processing of an
    /// entry point (palette, key, launcher), and it keeps the step from running ahead of that
    /// cleanup (collapsing the palette, etc.).
    pub fn start(state: &mut WindowState, entry: &UserCommandConfig, window: HWND) {
        use crate::presentation::command_registry::user_entries;

        if state.ui.command_sequence.take().is_some() {
            crate::presentation::windows::finish_action::sync_window(state);
            log::info!("command sequence: stopped because it was started again while running");
            Self::toast(state, crate::fl!("toast-command-sequence-stopped"));
            return;
        }
        match user_entries::resolve_steps(&entry.steps()) {
            Ok(steps) => {
                state.ui.command_sequence = Some(CommandSequence::new(steps, window));
                // While the sequence runs, it counts as "busy" for the finish action (#1460).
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

    /// Posts a re-check (does nothing if no sequence is running, or if one is already posted).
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

    /// Called just before delivering a marked modal, and notes the values to compare
    /// ([`DeliveryMark`]).
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `state_ptr` must point to a valid `WindowState` or be null. No
    /// other borrow from `state_ptr` may be alive at the time of the call (before entering the
    /// delivery arm).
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

    /// The delivery of a marked modal returned (see the module comment of [`modal_track`]).
    ///
    /// If neither a job nor a next modal occurred during the delivery, it is treated as a cancel
    /// and the reason to stop is raised (the module comment, "Stop conditions"). The actual stop is
    /// at the time of the re-check.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `state_ptr` must point to a valid `WindowState` or be null. No
    /// other borrow from `state_ptr` may be alive at the time of the call (after the delivery arm
    /// has returned).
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

    /// A generic-route job was submitted (`record_job_submission`).
    pub fn on_job_submitted(state: &mut WindowState, id: JobId) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.jobs.insert(id);
            watch.submissions += 1;
        }
    }

    /// A **continuation job** that does not pass through the generic route was submitted (#2677).
    /// It carries its result in a dedicated message and submits the main job on that delivery —
    /// resolving the name of a duplicate with a specified number of copies is an example.
    ///
    /// If this occurred inside a modal's delivery, that modal did not just close and end; there is
    /// a continuation. Without this notification, the confirmation would look as if nothing
    /// happened before and after the delivery, and the sequence would stop as a cancel (PR #2693
    /// review, P2). The job's outcome is not waited for (it is not put into `jobs`) — waiting for
    /// completion belongs to `has_pending_since`, and a failure is counted on the main job's side.
    pub fn on_continuation_submitted(state: &mut WindowState) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.submissions += 1;
        }
    }

    /// A modal's delivery **carried out its operation in place** (#3047) — the shell's Recycle Bin
    /// operations (permanent deletion, restore, emptying) run inside the delivery and start no job.
    ///
    /// Without this notification, a delivery during which something actually vanished or came
    /// back would look the same as a closed dialog (no job, no next modal), and the sequence would
    /// stop as a cancel. Call it **only when the operation changed something** — on a cancel of the
    /// shell's confirmation stay silent, so the sequence stops as before.
    pub fn on_modal_accomplished(state: &mut WindowState) {
        if let Some(watch) = Self::watch_mut(state) {
            watch.submissions += 1;
        }
    }

    /// A generic-route job completed (`handle_file_op_complete`). If it is a job the current step
    /// is waiting for, its outcome is noted.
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

    /// The re-check (the delivery target of [`AppMessage::AdvanceCommandSequence`]). If the
    /// current step has settled, runs the next step; if there is a reason to stop, removes the
    /// sequence and reports it.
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
        // Whether it is enabled is judged in **the context just before running it**. The previous
        // step changes the selection and the location, so checking everything together at the
        // start is meaningless.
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
        log::info!("command sequence: running {}", command.name);
        // Called directly, as with the palette and key input (routing it to the own window with
        // `SendMessageW` would make `&mut WindowState` doubled).
        unsafe {
            crate::presentation::command_handler::CommandHandler::handle(
                window,
                state,
                WPARAM(command.id),
                LPARAM(0),
            );
        }
        // A step that finished synchronously has settled here. A step that caused a job or a modal
        // still has a wait remaining at the time of the re-check, so the completion / delivery
        // exit posts again.
        Self::schedule_check(state, window);
    }

    /// Removes the sequence and reports why it stopped.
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
        log::info!("command sequence: aborted ({halt:?})");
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

    /// Whether the displayed tab of any pane is loading its list.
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
    /// The generic-route jobs the current step is waiting for (used by tests to build completion
    /// notifications).
    pub(crate) fn awaited_jobs_for_test(state: &WindowState) -> Vec<JobId> {
        state
            .ui
            .command_sequence
            .as_ref()
            .and_then(|sequence| sequence.current.as_ref())
            .map(|watch| watch.jobs.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Whether a reason to stop has been raised on the current step (used by tests to see whether
    /// the delivery exit wrote to the sequence).
    pub(crate) fn halted_for_test(state: &WindowState) -> bool {
        state
            .ui
            .command_sequence
            .as_ref()
            .and_then(|sequence| sequence.current.as_ref())
            .is_some_and(|watch| watch.halt.is_some())
    }

    /// Whether anything was reported as done on the current step — a job submitted, or a modal's
    /// delivery that carried out its operation in place (used by tests to see whether a delivery
    /// reported after the window was gone, #3073).
    pub(crate) fn accomplished_for_test(state: &WindowState) -> bool {
        state
            .ui
            .command_sequence
            .as_ref()
            .and_then(|sequence| sequence.current.as_ref())
            .is_some_and(|watch| watch.submissions > 0)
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

    /// The judgment of whether it has settled (a pure function). The point is that the reason to
    /// stop is looked at before the wait.
    #[test]
    fn judge_waits_for_jobs_modals_and_listings() {
        let idle = outside(modal(0, 0));
        assert_eq!(judge(&watch(), idle), Verdict::Next, "nothing happened");

        let mut busy = watch();
        busy.jobs.insert(JobId::from_raw(7));
        busy.submissions = 1;
        assert_eq!(
            judge(&busy, idle),
            Verdict::Wait,
            "waiting for a generic job"
        );
        assert_eq!(
            judge(
                &watch(),
                Outside {
                    jobs_pending: true,
                    ..idle
                }
            ),
            Verdict::Wait,
            "waiting for a job that does not pass through bookkeeping (Dedicated)"
        );
        assert_eq!(
            judge(&watch(), outside(modal(1, 1))),
            Verdict::Wait,
            "waiting for a modal"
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
            "waiting for a listing"
        );

        assert_eq!(
            judge(&watch(), outside(modal(0, 1))),
            Verdict::Next,
            "a closed modal proceeds unless the delivery exit raised a reason to stop"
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
            "the reason to stop is looked at before the wait"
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

    /// Maps the outcome of a completion onto the wait. A failure becomes `Failed`, a cancel
    /// becomes `Cancelled`, and a success raises nothing. The outcome of a **job it is not waiting
    /// for** (one submitted outside the sequence) does not stop it.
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
            assert_eq!(
                halt_of(&state),
                None,
                "stopped on a job it was not waiting for"
            );
            CommandSequenceController::on_job_complete(&mut state, id, &result);
            assert_eq!(halt_of(&state), expected, "{result:?}");
            assert!(CommandSequenceController::awaited_jobs_for_test(&state).is_empty());
        }
    }

    /// **While a sequence is running it must count as "busy" for the finish action (#1460), and be
    /// removed once it comes off.**
    ///
    /// If the ledger is forgotten at any of the 4 entrances and exits of a sequence (start,
    /// stopping a running sequence by starting it again, running to the end, abort), then in one
    /// case the power operation proceeds without waiting for the next step to be submitted, and in
    /// the other it never fires even after the sequence ends.
    #[test]
    fn every_way_in_and_out_of_a_sequence_updates_the_finish_action_ledger() {
        use crate::domain::config::UserCommandConfig;
        use crate::presentation::windows::finish_action;

        let main = window(0x1466);
        let entry = UserCommandConfig {
            steps: Some(vec!["select-all".to_string()]),
            ..Default::default()
        };

        // Start → stop again (start the running sequence once more).
        finish_action::reset_for_test();
        let mut state = create_test_state();
        state.ui.main_window = Some(main);
        CommandSequenceController::start(&mut state, &entry, main);
        assert!(
            state.ui.command_sequence.is_some(),
            "precondition: the sequence started"
        );
        assert!(!finish_action::all_idle(), "starting did not make it busy");
        CommandSequenceController::start(&mut state, &entry, main);
        assert!(
            state.ui.command_sequence.is_none(),
            "precondition: the sequence stopped"
        );
        assert!(
            finish_action::all_idle(),
            "stopping again did not clear busy"
        );

        // Running to the end (no steps remain).
        finish_action::reset_for_test();
        let mut state = running_state();
        state.ui.main_window = Some(main);
        finish_action::sync_window(&state);
        assert!(!finish_action::all_idle());
        CommandSequenceController::advance(&mut state, main);
        assert!(
            state.ui.command_sequence.is_none(),
            "precondition: the sequence ran to the end"
        );
        assert!(
            finish_action::all_idle(),
            "running to the end did not clear busy"
        );

        // Abort (the job being waited for failed). The toast giving the reason looks up the step
        // name, so make it a sequence holding one real step.
        finish_action::reset_for_test();
        let mut state = create_test_state();
        state.ui.main_window = Some(main);
        let steps =
            crate::presentation::command_registry::user_entries::resolve_steps(&["select-all"])
                .expect("select-all could not be resolved");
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
        assert!(
            state.ui.command_sequence.is_none(),
            "precondition: the sequence stopped"
        );
        assert!(finish_action::all_idle(), "abort did not clear busy");
        finish_action::reset_for_test();
    }

    /// Without a running sequence, the submission and completion notifications do nothing (they do
    /// not affect operations outside a sequence).
    #[test]
    fn hooks_are_inert_without_a_sequence() {
        let mut state = create_test_state();
        CommandSequenceController::on_job_submitted(&mut state, JobId::from_raw(1));
        CommandSequenceController::on_job_complete(&mut state, JobId::from_raw(1), &Ok(()));
        assert!(state.ui.command_sequence.is_none());
    }

    /// Only posts that run a modal loop **to the window where a sequence is running** are counted
    /// as modals. Posts to another window are not counted. When the sequence comes off, the count
    /// is discarded.
    #[test]
    fn modal_posts_are_counted_per_window_only_while_a_sequence_runs() {
        let a = window(0x1000);
        let b = window(0x2000);
        let overflow = AppMessage::ShowCommandOverflow { x: 0, y: 0 };
        assert!(
            !modal_track::note_posting(a, &overflow),
            "counted a post outside a sequence"
        );

        let sequence = CommandSequence::new(Vec::new(), a);
        assert!(
            !modal_track::note_posting(a, &AppMessage::SettingsChanged),
            "counted a post that does not open a modal"
        );
        assert!(
            !modal_track::note_posting(b, &overflow),
            "counted a post to another window without a sequence"
        );
        assert_eq!(modal_track::snapshot(a), modal(0, 0));
        assert!(modal_track::note_posting(a, &overflow));
        assert_eq!(modal_track::snapshot(a), modal(1, 1));
        modal_track::note_delivered(b);
        assert_eq!(
            modal_track::snapshot(a),
            modal(1, 1),
            "decreased on a delivery to another window"
        );
        modal_track::note_delivered(a);
        assert_eq!(modal_track::snapshot(a), modal(0, 1));

        assert!(modal_track::note_posting(a, &overflow));
        drop(sequence);
        assert_eq!(
            modal_track::snapshot(a),
            modal(0, 0),
            "the count remained after the sequence came off"
        );
        assert!(
            !modal_track::note_posting(a, &overflow),
            "kept counting after the sequence came off"
        );
    }
}
