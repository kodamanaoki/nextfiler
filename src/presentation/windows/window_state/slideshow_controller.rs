//! Preview slideshow (automatic advance at a fixed interval, #2015).
//!
//! **This module holds no advance rules at all.** The preview is designed to follow the list
//! cursor, and the advance verb [`PreviewAdvanceController::advance`] already owns all of it:
//! skipping folders and `..`, moving only the cursor, explicitly making the preview follow,
//! showing a toast at the edge, and (when the setting is on) crossing asynchronously into the
//! neighboring folder. This is only a thin container that calls that verb from the main window's
//! `WM_TIMER`, and it does not copy the rules (if they were copied, then once manual advance and
//! automatic advance behaved differently there would be no way to tell which one is right).
//!
//! ## The timer is re-armed at the merge point where "the preview content changed"
//!
//! From the single place (the only merge point) in [`PreviewController::update_for_selection`]
//! that rewrites `preview_shown`, [`SlideshowController::on_preview_changed`] is called and, if a
//! run is active, `SetTimer` is issued again. Manual advance, arrow keys, and the landing of a
//! crossing — every route that changes the preview content passes through here, so "count the
//! interval again from the moment it moved" takes effect on all routes with a change in one
//! place. A design that added the re-arming to each individual advance route (arrow keys, right
//! click, crossing completion) instead of the merge point would leave a hole of a forgotten
//! re-arm every time a new advance route is added.
//!
//! ## The edge stops in one place ([`PreviewAdvanceController::report_no_more`])
//!
//! The exits for "there are no more files" used to be in three places inside
//! [`PreviewAdvanceController`] (when no crossing is needed at all, when the listing failed, and
//! when no neighbor was found). Unless the slideshow is stopped also when a crossing fails
//! asynchronously, `advance` hits the same edge again on the next tick and a toast appears —
//! toasts pile up once per interval. Writing the stopping code separately at all three exits
//! would bring the bug back as soon as one of them is forgotten, so they are merged into the
//! single exit `report_no_more`, and the slideshow is stopped only there.
//!
//! ## A tick does not advance while "an advance is still in progress"
//!
//! `SetTimer` keeps firing periodically, but a single advance does not finish synchronously —
//! preview generation (`preview_in_flight`), the listing of the crossing's parent
//! (`preview_advance`), and the landing of the destination folder's listing
//! (`pending_advance_landing`) are all asynchronous, and on a slow FS they take longer than the
//! interval. Advancing again while one is in progress breaks in two ways: the job being generated
//! is discarded and the run jumps to the next file while still showing "Loading…", or the listing
//! of the same neighbor is thrown again and the preceding navigation is canceled. A tick
//! **returns without doing anything** while one is in progress, and the side that finishes (the
//! merge point of `handle_preview_ready` and `update_for_selection`) re-arms the timer and counts
//! the interval again.

use super::{AdvanceOrigin, PreviewAdvanceController, PreviewController, WindowState};
use crate::application::roles_updater::ViewId;
use crate::presentation::constants::timer::SLIDESHOW_TIMER_ID;

/// Identifier of a run. It advances by one at every start (`LayoutState::slideshow_runs`).
///
/// An asynchronous advance (the listing and landing of a crossing) can outlive its run — after the
/// user stops and immediately starts the next one, the failure of a listing thrown by the
/// **previous run** arrives. If "stop on failure" were applied then without checking the run, the
/// failure of the previous run would silently stop the current run (PR#2077 review P2). It is
/// carried along with the advance, and the match is checked when stopping
/// (`SlideshowController::stop_run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlideshowRunId(pub u64);

/// A running slideshow.
pub struct SlideshowRun {
    /// Identifier of this run.
    pub id: SlideshowRunId,
    /// The tab it was started in. At every tick it is checked against the active tab and the run
    /// stops if they differ (so that the cursor of another tab does not move on its own).
    pub view_id: ViewId,
    /// Advance interval (ms). It is read from the config at start and fixed (changing the config
    /// during a run is not reflected, per the convention of
    /// `AppConfig::preview_slideshow_interval_secs`).
    pub interval_ms: u32,
}

/// Why the slideshow was stopped. It decides which message to show (or whether to stay silent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The user stopped it with the toggle.
    User,
    /// It ended naturally — it reached the edge of the folder, or moved to another tab. A toast
    /// announces it (the user did not stop it, so without stating why it stopped it would look like
    /// "the advance broke").
    Ended,
    /// Stop silently. This is the case when the preview is closed — the user closed it
    /// themselves, and showing a toast about the feature they just closed would amount to "I
    /// closed it, yet it still says something".
    Silent,
}

pub struct SlideshowController;

impl SlideshowController {
    /// Stops if running, otherwise starts (the body of the `preview-slideshow` command).
    pub fn toggle(state: &mut WindowState) {
        if Self::is_running(state) {
            Self::stop(state, StopReason::User);
        } else {
            Self::start(state);
        }
    }

    /// Starts the slideshow. If the preview is hidden it does not start and answers with a toast.
    fn start(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !PreviewController::is_active(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-advance-unavailable"
                )));
            }
            return;
        }

        // No preview is built while the Details tab is shown (#1507). So that the run does not
        // go on without the advance target being visible, switch to the preview and reissue it
        // before starting.
        if state.ui.layout_state.side_pane_tab == crate::domain::config::SidePaneTab::Details {
            PreviewController::apply_tab(state, crate::domain::config::SidePaneTab::Preview);
            PreviewController::update_for_selection(
                state,
                state.ui.pane_manager.active_pane_index(),
            );
        }

        let interval_secs = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().preview_slideshow_interval_secs())
            .unwrap_or(crate::domain::config::DEFAULT_SLIDESHOW_INTERVAL_SECS as u32);
        let interval_ms = interval_secs.saturating_mul(1000);

        let pane_index = state.ui.pane_manager.active_pane_index();
        let view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;

        state.ui.layout_state.slideshow_runs += 1;
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: SlideshowRunId(state.ui.layout_state.slideshow_runs),
            view_id,
            interval_ms,
        });
        Self::arm_timer(state);

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::info(crate::fl!(
                "toast-preview-slideshow-started",
                seconds = interval_secs
            )));
        }
    }

    /// Stops **that run** if it is still running (the form called from the completion of an
    /// asynchronous advance).
    ///
    /// The [`SlideshowRunId`] carried along with the advance is matched against the current run,
    /// and nothing is done if they differ — so that the failure of a listing thrown by a previous
    /// run does not stop the current run the user restarted.
    pub fn stop_run(state: &mut WindowState, run: SlideshowRunId, reason: StopReason) -> bool {
        if state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .is_none_or(|current| current.id != run)
        {
            return false;
        }
        Self::stop(state, reason)
    }

    /// Stops the slideshow. Returns `true` if it was running.
    pub fn stop(state: &mut WindowState, reason: StopReason) -> bool {
        use crate::presentation::components::toast_notification::ToastOptions;

        if state.ui.layout_state.slideshow.take().is_none() {
            return false;
        }
        Self::kill_timer(state);
        // A crossing wait (the parent is being listed) started by a tick of this run is discarded
        // together with the run. If it were kept, the result that arrives would take the user to
        // the neighboring folder after "stopped". A crossing the user started by hand is
        // unrelated to this stop, so it is kept (`PendingAdvance::origin`). Once the navigation
        // has already been thrown (waiting for the landing), the move itself is settled, so it is
        // left alone — even if the landing point were cleared here, the result would only be
        // "moved to the neighbor but the cursor is on `..`"; it would not become a move that
        // never happened.
        if state
            .ui
            .layout_state
            .preview_advance
            .as_ref()
            .is_some_and(|pending| matches!(pending.origin, AdvanceOrigin::Slideshow(_)))
        {
            state.ui.layout_state.preview_advance = None;
        }

        let message = match reason {
            StopReason::User => Some(crate::fl!("toast-preview-slideshow-stopped")),
            StopReason::Ended => Some(crate::fl!("toast-preview-slideshow-ended")),
            StopReason::Silent => None,
        };
        if let Some(message) = message
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::info(message));
        }
        true
    }

    /// Called from the main window's `WM_TIMER` ([`SLIDESHOW_TIMER_ID`]).
    pub fn on_tick(state: &mut WindowState) {
        let Some((run_id, run_view_id)) = state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .map(|run| (run.id, run.view_id))
        else {
            // A left-behind tick (one that arrived right after stopping, etc.). Just make sure the
            // timer is stopped.
            Self::kill_timer(state);
            return;
        };

        if !PreviewController::is_active(state) {
            Self::stop(state, StopReason::Silent);
            return;
        }

        let pane_index = state.ui.pane_manager.active_pane_index();
        let active_view_id = state.ui.pane_manager.panes[pane_index].active_tab().view_id;
        if active_view_id != run_view_id {
            Self::stop(state, StopReason::Ended);
            return;
        }

        // If the previous advance is still in progress (generating, listing a crossing, or waiting
        // for a landing), do not stack another on it (module doc). The timer keeps firing
        // periodically, so it continues on the next tick or when the side that finished re-arms it.
        if Self::advance_in_progress(state, pane_index) {
            return;
        }

        // At the edge, the `advance` side stops it via `PreviewAdvanceController::report_no_more`.
        PreviewAdvanceController::advance_from(
            state,
            crate::presentation::windows::window_state::AdvanceDirection::Next,
            AdvanceOrigin::Slideshow(run_id),
        );
    }

    /// Whether the previous advance has not finished yet.
    ///
    /// While any of three conditions holds, "what is being shown now" is not settled: waiting for
    /// preview generation (`preview_in_flight`) / waiting for the listing of the crossing's parent
    /// (`preview_advance`) / waiting for the landing of the destination folder's listing
    /// (`pending_advance_landing`; from when `on_siblings_ready` throws the navigation until the
    /// first listing is settled, both the current location and the listing stay at the end of the
    /// old folder, so advancing here would throw a new crossing again and cancel the preceding
    /// navigation).
    fn advance_in_progress(state: &WindowState, pane_index: usize) -> bool {
        state.ui.layout_state.preview_in_flight.is_some()
            || state.ui.layout_state.preview_advance.is_some()
            // Even after resolution is done, the creation of the IPreviewHandler continues on a
            // worker (#1363).
            || super::PreviewController::awaiting_handler(state)
            || state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .pending_advance_landing
                .is_some()
    }

    /// Called from the merge point of [`PreviewController::update_for_selection`] and from
    /// `PreviewController::handle_preview_ready`, where the content was actually shown. If a run is
    /// active, it re-arms the timer and counts the interval again from that point.
    pub fn on_preview_changed(state: &mut WindowState) {
        if Self::is_running(state) {
            Self::arm_timer(state);
        }
    }

    pub fn is_running(state: &WindowState) -> bool {
        state.ui.layout_state.slideshow.is_some()
    }

    fn arm_timer(state: &WindowState) {
        use windows::Win32::UI::WindowsAndMessaging::SetTimer;

        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        let Some(run) = state.ui.layout_state.slideshow.as_ref() else {
            return;
        };
        // SAFETY: just sets a known timer ID on a valid main window handle.
        unsafe {
            let _ = SetTimer(Some(hwnd), SLIDESHOW_TIMER_ID, run.interval_ms, None);
        }
    }

    fn kill_timer(state: &WindowState) {
        use windows::Win32::UI::WindowsAndMessaging::KillTimer;

        let Some(hwnd) = state.ui.main_window else {
            return;
        };
        // SAFETY: same as `arm_timer`.
        unsafe {
            let _ = KillTimer(Some(hwnd), SLIDESHOW_TIMER_ID);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item,
    };

    fn state_with_items(
        items: Vec<crate::domain::file_system::FileItem>,
        target: &str,
    ) -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
        state
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    /// `toggle` starts a run, and `on_tick` calls the advance verb (`advance`) to move to the next
    /// file.
    ///
    /// **It breaks if `SlideshowController` computes the advance target on its own** (that there is
    /// no branch that computes it in the first place can be confirmed only by this one test — the
    /// only test that guarantees "it just calls").
    #[test]
    fn starting_arms_a_run_and_a_tick_advances_to_the_next_file() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );

        SlideshowController::toggle(&mut state);
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "starting should set the slideshow running"
        );

        SlideshowController::on_tick(&mut state);

        assert_eq!(
            focused_index(&state),
            Some(1),
            "a tick should move the cursor to the next file"
        );
    }

    /// The second `toggle` stops it.
    ///
    /// **It fails if `toggle` is implemented as "always start"** (it stays `Some` the second time
    /// too).
    #[test]
    fn toggling_again_stops_the_run() {
        let mut state = state_with_items(vec![mk_item("first.txt")], "first.txt");

        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        SlideshowController::toggle(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "the second toggle should stop it"
        );
    }

    /// It does not start when the preview is hidden.
    ///
    /// **It fails without the gate of `PreviewController::is_active`** (it starts running while
    /// hidden).
    #[test]
    fn starting_with_the_preview_hidden_does_not_arm() {
        let mut state = state_with_items(vec![mk_item("first.txt")], "first.txt");
        state.ui.layout_state.preview_visible = false;

        SlideshowController::toggle(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "it should not start running while the preview is hidden"
        );
    }

    /// A tick on the last file ends the run at the edge. The cursor does not move
    /// (no `config_repository` = the same behavior as `advance` with crossing off).
    ///
    /// **It fails unless `on_tick` is linked to the edge notification
    /// (`PreviewAdvanceController::report_no_more`)** (the run stays `Some`).
    #[test]
    fn a_tick_at_the_last_file_ends_the_run() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "reaching the edge should end the run"
        );
        assert_eq!(focused_index(&state), Some(0), "the cursor should not move");
    }

    /// A tick after the preview was closed following the start ends the run.
    ///
    /// **It fails without the `is_active` check at the top of `on_tick`** (it keeps calling
    /// `advance` while closed).
    #[test]
    fn a_tick_after_the_preview_was_closed_ends_the_run() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());
        state.ui.layout_state.preview_visible = false;

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "a tick after closing should end the run"
        );
        assert_eq!(focused_index(&state), Some(0), "the cursor should not move");
    }

    /// A tick after another tab (with a different `view_id`) became active following the start
    /// ends the run. The cursor does not move.
    ///
    /// **It fails without the `view_id` check** (the cursor of the other tab moves on its own).
    #[test]
    fn a_tick_on_a_different_tab_ends_the_run() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());
        // Create the same situation as switching to another tab by shifting the noted view_id
        // (`pane_test_support` has no way to add a tab while keeping the mock list, so only the
        // check is measured, as the contract says).
        state.ui.layout_state.slideshow.as_mut().unwrap().view_id = ViewId(u64::MAX);

        SlideshowController::on_tick(&mut state);

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "having moved to another tab should end the run"
        );
        assert_eq!(focused_index(&state), Some(0), "the cursor should not move");
    }

    /// Closing the preview stops the run **on the spot** (without waiting for the next tick).
    ///
    /// **It fails unless `stop` is called from the OFF branch of `PreviewController::toggle`** —
    /// even after closing, `slideshow` stays `Some`, and when the interval is long, merely
    /// reopening makes the original timer, still alive, resume on its own (PR#2077 review P2).
    #[test]
    fn closing_the_preview_stops_the_run_immediately() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        assert!(state.ui.layout_state.slideshow.is_some());

        PreviewController::toggle(&mut state, windows::Win32::Foundation::HWND::default());

        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "the run should disappear at the moment of closing (without waiting for a tick)"
        );
    }

    /// A tick while preview generation has not finished yet does not advance.
    ///
    /// **It fails if `preview_in_flight` is removed from `advance_in_progress`** — on a slow FS
    /// the next tick discards the old job without the content ever being shown, and keeps
    /// skipping files while showing only "Loading…" (PR#2077 review P2).
    #[test]
    fn a_tick_while_the_preview_is_still_loading_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        state.ui.layout_state.preview_in_flight =
            Some(crate::application::job_manager::JobId::from_raw(41));

        SlideshowController::on_tick(&mut state);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "it should not advance while generating"
        );
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "the run should continue (wait rather than stop)"
        );
    }

    /// A tick while waiting for the listing of the crossing's parent does not advance.
    ///
    /// **It fails if `preview_advance` is removed from `advance_in_progress`.**
    #[test]
    fn a_tick_while_a_crossing_is_pending_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        let origin = AdvanceOrigin::Slideshow(current_run(&state));
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, origin));

        SlideshowController::on_tick(&mut state);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "it should not advance while listing"
        );
        assert!(state.ui.layout_state.slideshow.is_some());
    }

    /// A tick while waiting for the landing of the destination folder's listing does not advance.
    ///
    /// **It fails if `pending_advance_landing` is removed from `advance_in_progress`** — from
    /// when the navigation is thrown until the first listing is settled, both the current
    /// location and the listing stay at the end of the old folder, so advancing here would throw
    /// the crossing to the same neighbor again and cancel the preceding navigation (PR#2077
    /// review P2).
    #[test]
    fn a_tick_while_landing_in_the_next_folder_does_not_advance() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        SlideshowController::toggle(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(super::super::tab::PendingAdvanceLanding {
            job: crate::application::job_manager::JobId::from_raw(42),
            landing: super::super::AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::Slideshow(current_run(&state)),
        });

        SlideshowController::on_tick(&mut state);

        assert_eq!(
            focused_index(&state),
            Some(0),
            "it should not advance while landing"
        );
        assert!(state.ui.layout_state.slideshow.is_some());
    }

    /// On stop, the crossing wait started by a tick of this run is discarded, and the crossing
    /// wait the user started by hand is kept.
    ///
    /// **The first half fails if the cleanup of `preview_advance` is removed from `stop`** — it
    /// was stopped while the parent was being listed, yet the result that arrives takes the user
    /// to the neighboring folder after "stopped". **The second half fails if it is discarded
    /// unconditionally without looking at the source** (PR#2077 review P2).
    #[test]
    fn stopping_drops_the_crossing_the_run_started_but_keeps_a_manual_one() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        SlideshowController::toggle(&mut state);
        let origin = AdvanceOrigin::Slideshow(current_run(&state));
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, origin));
        SlideshowController::stop(&mut state, StopReason::User);
        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "the crossing wait started by the run should be discarded with the run"
        );

        SlideshowController::toggle(&mut state);
        state.ui.layout_state.preview_advance = Some(pending_crossing(&state, AdvanceOrigin::User));
        SlideshowController::stop(&mut state, StopReason::User);
        assert!(
            state.ui.layout_state.preview_advance.is_some(),
            "the crossing wait the user started by hand should be kept"
        );
    }

    fn current_run(state: &WindowState) -> SlideshowRunId {
        state
            .ui
            .layout_state
            .slideshow
            .as_ref()
            .expect("a run is assumed to be active")
            .id
    }

    /// The run identifier advances at every start (the premise for not mistaking the asynchronous
    /// completion of a previous run for the current run; the check in `stop_run` rests on it).
    #[test]
    fn each_start_gets_a_fresh_run_id() {
        let mut state = state_with_items(vec![mk_item("only.txt")], "only.txt");

        SlideshowController::toggle(&mut state);
        let first = current_run(&state);
        SlideshowController::toggle(&mut state);
        SlideshowController::toggle(&mut state);
        let second = current_run(&state);

        assert_ne!(
            first, second,
            "a restarted run should have a different identifier"
        );
        assert!(
            !SlideshowController::stop_run(&mut state, first, StopReason::Silent),
            "the identifier of a previous run should not stop the current run"
        );
        assert!(state.ui.layout_state.slideshow.is_some());
        assert!(SlideshowController::stop_run(
            &mut state,
            second,
            StopReason::Silent
        ));
        assert!(state.ui.layout_state.slideshow.is_none());
    }

    /// Builds a crossing wait (in a form that passes the check of `on_siblings_ready`. Here only
    /// that a tick does not advance and that `stop` discards it are examined, so the values of the
    /// parent and the origin are not used in any check).
    fn pending_crossing(
        state: &WindowState,
        origin: AdvanceOrigin,
    ) -> super::super::layout_state::PendingAdvance {
        super::super::layout_state::PendingAdvance {
            job_id: crate::application::job_manager::JobId::from_raw(43),
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            dir: super::super::AdvanceDirection::Next,
            origin,
            parent: crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\"),
            ),
            from_folder_name: "a".to_string(),
            generation: state.ui.layout_state.preview_generation,
        }
    }

    /// A tick without a run does nothing (a left-behind tick).
    ///
    /// **It fails if `on_tick` calls `advance` without looking at whether `slideshow` exists**
    /// (the cursor moves).
    #[test]
    fn a_stale_tick_without_a_run_moves_nothing() {
        let mut state = state_with_items(
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        assert!(
            state.ui.layout_state.slideshow.is_none(),
            "precondition: no run is active"
        );

        SlideshowController::on_tick(&mut state);

        assert_eq!(focused_index(&state), Some(0), "the cursor should not move");
    }
}
