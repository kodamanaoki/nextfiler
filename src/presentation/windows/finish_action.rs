//! The reservation of the job-finish action, and the process-wide ledger of "processing"
//! (#1460).
//!
//! When a power operation (sleep / hibernate / shut down) is reserved in the combo of the progress
//! dialog, the countdown (`finish_action_countdown_dialog`) appears once **no general-route job
//! is left in any window of the process**, and runs it unless it is canceled.
//!
//! # Why per process
//!
//! `JobManager` and `processing_tasks_count` exist **per window** (#798). Looking at the count of
//! a single window would shut down while a copy is running in another window. So each window
//! writes its own "is it processing" into this ledger, and the decision is made on the ledger as
//! a whole. Windows do not peek at each other's `WindowState` (another window may be holding a
//! `&mut` inside a modal loop).
//!
//! # What "processing" consists of
//!
//! - General-route jobs (`processing_tasks_count > 0`). The increments and decrements sit one each
//!   in the submission junction `record_job_submission` and the completion junction
//!   `handle_file_op_complete`, and both call [`sync_window`] right after. `Dedicated`-route jobs
//!   (fetching a listing, etc.) are not counted — `processing_tasks_count` does not count them
//!   either, by the same dividing line.
//! - The built-in command sequence (#1536, `command_sequence`). Between a job's completion and the
//!   submission of the next step the count is 0, so the sequence itself is regarded as
//!   processing.
//!
//! When a window is destroyed it is removed from the ledger ([`forget_window`]). However, **a
//! window destroyed while processing is not counted as "settled"**. Closing a window does not
//! stop the jobs `JobManager` is running (it has no `Drop`, and the worker threads keep writing as
//! they are), yet the completion notification does not reach the destroyed window and nobody
//! decrements the count. Treating it as settled the moment it is removed would cut the power while
//! the remaining jobs are writing. Since there is no way to count their end, such windows keep
//! being counted as orphans, and the reservation does not fire in this process (the safe side;
//! when the last window closes the whole process ends anyway).
//!
//! # Attention (#2669) comes from the same ledger
//!
//! On each window's "processing → settled" transition, an [`AppMessage::RequestAttention`] is
//! posted ([`attention`](crate::presentation::windows::attention)). Unlike the reservation, it
//! does not wait for all windows.
//!
//! # The reservation is one-shot
//!
//! Both running and canceling return it to "do nothing". It is not written to the config.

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

/// The number of seconds of the countdown.
pub const COUNTDOWN_SECONDS: u32 = 60;

/// The Win32-independent body of the ledger.
#[derive(Debug, Default)]
pub struct Ledger {
    /// The windows that are processing (handle values).
    busy: HashSet<isize>,
    /// The number of windows destroyed while processing (module comment). Held as a count, not
    /// left in the set of handle values — a destroyed window's handle value may be reused by a
    /// new window, and if it were left in the set it would be erased by that window's write.
    orphaned: usize,
    /// The number of times a window entered processing (never decreases). The countdown notes the
    /// value at the time it opened, and if it has changed regards it as "a job ran in the
    /// meantime" — a short job (a rename, etc.) that starts and ends within the 1-second re-check
    /// looks settled at the time of the re-check, so the state alone cannot catch it.
    generation: u64,
    reservation: FinishAction,
}

impl Ledger {
    /// Writes a window's "processing" and returns whether **this write settled all windows**.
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

    /// Removes a window that is being destroyed from the ledger. A window that was processing is
    /// counted as an orphan, and `true` is returned.
    ///
    /// **This call never makes a transition to the settled state** — removing a window that was
    /// not processing changes nothing overall, and a window that was processing remains as an
    /// orphan.
    pub fn forget(&mut self, window: isize) -> bool {
        let orphaned = self.busy.remove(&window);
        if orphaned {
            self.orphaned += 1;
        }
        orphaned
    }

    /// Whether this window is processing.
    pub fn is_busy(&self, window: isize) -> bool {
        self.busy.contains(&window)
    }

    /// Writes a window's "processing" and returns the transition. `window_settled` is true only
    /// for a write in which **this window** settled from processing (attention, #2669) — it does
    /// not fire on a rewrite that stays settled (called on every advance of the sequence and every
    /// re-listing). `all_settled` is the same as the return value of
    /// [`set_busy`](Self::set_busy).
    pub fn transition(&mut self, window: isize, busy: bool) -> BusyTransition {
        let was_busy = self.is_busy(window);
        let all_settled = self.set_busy(window, busy);
        BusyTransition {
            window_settled: was_busy && !busy,
            all_settled,
        }
    }

    /// Whether all windows are settled and there are no orphaned jobs either.
    pub fn all_idle(&self) -> bool {
        self.busy.is_empty() && self.orphaned == 0
    }

    /// Whether there has been a window destroyed while processing (the reservation does not fire
    /// in this process).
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

/// The result of [`Ledger::transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusyTransition {
    /// This window settled from processing.
    pub window_settled: bool,
    /// This write settled all windows.
    pub all_settled: bool,
}

thread_local! {
    /// The UI thread's ledger. All windows ride on the same UI thread (#798).
    static LEDGER: RefCell<Ledger> = RefCell::new(Ledger::default());
    /// The handle values of the combos that mirror the reservation ("When done:" in the progress
    /// dialog). When the reservation changes it is mirrored to all of them — so that, whichever
    /// dialog changes it, the other dialogs' displays do not stay stale.
    static COMBOS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

fn with<R>(f: impl FnOnce(&mut Ledger) -> R) -> R {
    LEDGER.with(|l| f(&mut l.borrow_mut()))
}

/// The current reservation.
pub fn reservation() -> FinishAction {
    with(|l| l.reservation())
}

/// Whether all windows are settled.
pub fn all_idle() -> bool {
    with(|l| l.all_idle())
}

/// Whether there has been a window destroyed while processing ([`Ledger::has_orphans`]).
pub fn has_orphans() -> bool {
    with(|l| l.has_orphans())
}

/// The number of times a window entered processing ([`Ledger::generation`]).
pub fn generation() -> u64 {
    with(|l| l.generation())
}

/// Posts a toast to any of the remaining main windows (other than `except`). So that the user is
/// told the reservation was canceled even if the window that caused the cancellation is gone.
pub fn notify_other_window(except: HWND, message: String) {
    if let Some(target) = crate::presentation::windows::window_registry::all()
        .into_iter()
        .find(|w| *w != except)
    {
        post_app_message(target, AppMessage::FinishActionNotice { message });
    }
}

/// Changes the reservation and mirrors it to all the registered combos (`CB_SETCURSEL` does not
/// raise `CBN_SELCHANGE`, so the reservation is not written again from where it was mirrored).
pub fn set_reservation(action: FinishAction) {
    with(|l| l.set_reservation(action));
    log::info!("finish action: reservation = {action:?}");
    let combos = COMBOS.with(|c| c.borrow().clone());
    for raw in combos {
        let combo = HWND(raw as *mut _);
        // SAFETY: a child control created at registration. Whether it has been destroyed is
        // checked with `IsWindow`.
        if unsafe { IsWindow(Some(combo)) }.as_bool() {
            select_in_combo(combo, action);
        }
    }
}

/// Fills the combo with choices and selects the current reservation.
///
/// **Operations that cannot be used on this machine are not added** (for example "Hibernate" on a
/// machine with no hibernation file). Combo items cannot be disabled individually, so adding one
/// would let it be chosen and fail at the 0-second mark. For that reason the position of an item
/// and the position in [`FinishAction::ALL`] do not match — each item carries its position in
/// `ALL` as item data, and reading and writing go through that.
pub fn fill_combo(combo: HWND, label: impl Fn(FinishAction) -> String) {
    for action in FinishAction::ALL {
        if !crate::infrastructure::power::is_available(action) {
            continue;
        }
        // SAFETY: a combo the caller created. The string is valid only during the call.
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

/// Selects the item for `action` in the combo. Selects nothing if it is not listed.
pub fn select_in_combo(combo: HWND, action: FinishAction) {
    // SAFETY: a query and selection on a live combo.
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

/// The operation currently selected in the combo.
pub fn combo_selection(combo: HWND) -> Option<FinishAction> {
    // SAFETY: a query on a live combo.
    unsafe {
        let index = SendMessageW(combo, CB_GETCURSEL, None, None).0;
        if index == CB_ERR as isize {
            return None;
        }
        let data = SendMessageW(combo, CB_GETITEMDATA, Some(WPARAM(index as usize)), None).0;
        FinishAction::from_index(usize::try_from(data).ok()?)
    }
}

/// Registers a combo that mirrors the reservation (the progress dialog's `on_create`).
pub fn register_combo(combo: HWND) {
    COMBOS.with(|c| c.borrow_mut().push(combo.0 as isize));
}

/// Unregisters a combo (the progress dialog's `on_destroy`).
pub fn unregister_combo(combo: HWND) {
    COMBOS.with(|c| c.borrow_mut().retain(|raw| *raw != combo.0 as isize));
}

/// Re-reads a window's "processing" from its `WindowState` and writes it to the ledger.
///
/// If this write settled all windows and there is a reservation, an
/// [`AppMessage::CheckFinishAction`] is posted to this window. **The countdown is not shown on the
/// spot** — this runs in the middle of completion handling or the sequence's decision, and the
/// decision must not be finalized ahead of the rest of it (submitting the next step, re-listing).
/// It is checked again at the destination of the post.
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
    // Attention (#2669) is raised on **this window's** transition (not all windows — even if
    // another window is processing, this window's completion is announced). Like the reservation,
    // it is posted, and "is it still settled" is checked again at the delivery target.
    if window_settled {
        post_app_message(
            window,
            AppMessage::RequestAttention(
                crate::presentation::windows::attention::AttentionReason::Settled,
            ),
        );
    }
}

/// Whether the window is processing (the re-check at the attention delivery target, #2669).
pub fn window_busy(window: HWND) -> bool {
    with(|l| l.is_busy(window.0 as isize))
}

/// Removes a window that is being destroyed from the ledger (`WM_DESTROY`). A window destroyed
/// while processing is left as an orphan ([`Ledger::forget`]), so no re-check is posted from here.
///
/// Once an orphan appears, the reservation does not fire in this process. **Withdraw the
/// reservation, bring all the combos' displays in line with the facts, and tell the remaining
/// windows** — if only the display stayed at "Shut down", the user would believe the reservation
/// is alive and walk away.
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

/// Whether any main window is disabled by a modal.
///
/// A screen that waits for the user's decision (an error, a transfer report, a sync preview, etc.)
/// disables its owner's main window. The countdown does not advance meanwhile (Recommendation B).
pub fn any_main_window_disabled() -> bool {
    crate::presentation::windows::window_registry::all()
        .into_iter()
        // SAFETY: the windows in the ledger are live main windows.
        .any(|w| unsafe { !IsWindowEnabled(w).as_bool() })
}

/// The decision at each second of the countdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// The reservation was withdrawn, or a job started running again. Close the window and go back
    /// to waiting (the reservation is kept).
    Abort,
    /// A modal is open. The seconds do not advance.
    Pause,
    /// Advanced by 1 second. The remaining seconds.
    Continue(u32),
    /// Reached 0. Execute.
    Execute,
}

/// The decision when 1 second has passed with `remaining` seconds left (a pure function).
///
/// The order of looking is "reasons to stop → reasons to wait → advance". If it kept waiting
/// because a modal exists although a job started running, it could proceed to execution the
/// moment the modal closes, before the job ends.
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
        assert!(!ledger.set_busy(1, false), "window 2 is still processing");
        assert!(!ledger.all_idle());
        assert!(ledger.set_busy(2, false), "the last window settled");
        assert!(ledger.all_idle());
    }

    #[test]
    fn staying_idle_is_not_a_transition() {
        let mut ledger = Ledger::default();
        assert!(
            !ledger.set_busy(1, false),
            "a window that was settled from the start does not make a transition"
        );
        ledger.set_busy(1, true);
        assert!(ledger.set_busy(1, false));
        assert!(
            !ledger.set_busy(1, false),
            "the second write does not make a transition"
        );
    }

    /// Attention (#2669) is decided per window. Even if another window is processing, this
    /// window's transition is reported.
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
            "window 1's transition is reported even though window 2 is processing"
        );
        assert_eq!(
            ledger.transition(2, false),
            BusyTransition {
                window_settled: true,
                all_settled: true
            }
        );
    }

    /// It does not fire on writes that are not transitions (staying settled, staying processing,
    /// entering processing). `sync_window` is called on every advance of the sequence and every
    /// re-listing, so if this breaks the flashing repeats.
    #[test]
    fn only_busy_to_idle_settles_a_window() {
        let mut ledger = Ledger::default();
        assert!(
            !ledger.transition(1, false).window_settled,
            "settled from the start"
        );
        assert!(
            !ledger.transition(1, true).window_settled,
            "entering processing"
        );
        assert!(
            !ledger.transition(1, true).window_settled,
            "staying processing"
        );
        assert!(
            ledger.transition(1, false).window_settled,
            "processing -> settled"
        );
        assert!(
            !ledger.transition(1, false).window_settled,
            "a rewrite that stays settled"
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
            "a rewrite that stays processing is not counted"
        );
        ledger.set_busy(1, false);
        assert_eq!(
            ledger.generation(),
            start + 1,
            "the settling side is not counted"
        );
        ledger.set_busy(1, true);
        assert_eq!(ledger.generation(), start + 2);
    }

    /// When an orphan appears, the reservation is withdrawn and all the combos' displays are
    /// brought in line with the facts (if only the display stayed, the user would believe the
    /// reservation is alive and walk away).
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

    /// The jobs of a window destroyed while processing keep running (`JobManager` does not stop
    /// them), yet their completion can no longer be counted. Treating the window as settled once
    /// removed would cut the power in the middle of that writing.
    #[test]
    fn destroying_a_busy_window_keeps_the_process_busy() {
        let mut ledger = Ledger::default();
        ledger.set_busy(1, true);
        ledger.set_busy(2, true);
        ledger.set_busy(2, false);
        assert!(
            ledger.forget(1),
            "a window that was processing is counted as an orphan"
        );
        assert!(
            !ledger.all_idle(),
            "treated as settled although there is an orphaned job"
        );

        // Even if the destroyed window's handle value is reused by a new window, the orphan does
        // not disappear.
        assert!(!ledger.set_busy(1, true));
        assert!(
            !ledger.set_busy(1, false),
            "settled by the write of the reused window"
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
            "reasons to stop are looked at before reasons to wait"
        );
    }

    #[test]
    fn tick_pauses_while_a_modal_is_open() {
        assert_eq!(tick_decision(30, true, true, true), Tick::Pause);
        assert_eq!(
            tick_decision(1, true, true, true),
            Tick::Pause,
            "does not execute while a modal exists, even with 1 second left"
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
        assert!(!all_idle(), "a window running a sequence is processing");

        state.ui.command_sequence = None;
        sync_window(&state);
        assert!(all_idle());
        reset_for_test();
    }

    /// Between the steps of a sequence (#1536) the window is processing even if the job count is
    /// 0 — the grounds for attention (#2669) not firing at every step.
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
        assert!(window_busy(window), "treated as settled between steps");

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
