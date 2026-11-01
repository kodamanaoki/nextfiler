//! State held between receiving the first stroke of a two-stroke sequence (`"X K" = "command"`) and
//! waiting for the second (#1351).
//!
//! The binding table ([`binding`](crate::presentation::keyboard::binding)) owns whether a chord is
//! a prefix and how the second stroke is looked up; this module owns only "are we waiting now".
//!
//! ## Who touches it, and when
//!
//! - **Begin**: stage 3 of `dispatch` calls [`begin`](KeyPrefixController::begin) when the pressed
//!   chord is a prefix.
//! - **Second stroke**: [`KeyEventFilter`], **ahead of the global stage**, forwards every key other
//!   than a modifier to `dispatch` unconditionally while the list / tree has focus. The start of
//!   `dispatch` calls [`take`](KeyPrefixController::take) and resolves it (the second stroke may be
//!   `Enter` / `Tab` / a digit / `Ctrl`+letter, so unless it is picked up before the special stage
//!   and the global stage, they would steal it).
//! - **Cancel**: besides the second stroke above, a keystroke that reaches anything other than the
//!   list / tree ([`KeyEventFilter`]), the list / tree / home gaining focus, and the window being
//!   deactivated. **There is no timeout** — the status bar keeps showing the wait, so the state is
//!   visible even if left alone.
//!
//! The state lives in a [`Cell`]. [`KeyEventFilter`] and `WM_ACTIVATE` hold only a `&WindowState`,
//! but both are on the canceling side, so it is arranged that they can write without taking a
//! mutable borrow.
//!
//! [`KeyEventFilter`]: crate::presentation::key_event_filter
//! [`Cell`]: std::cell::Cell

use super::WindowState;
use crate::presentation::keyboard::binding::{Chord, Scope};

/// The pending first stroke and the focus context it was pressed in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PendingPrefix {
    pub chord: Chord,
    /// The second stroke is looked up in this scope. A focus change cancels the wait, so it is the
    /// same at the time of the second stroke.
    pub scope: Scope,
}

pub struct KeyPrefixController;

impl KeyPrefixController {
    /// Receives the first stroke and starts waiting.
    pub fn begin(state: &WindowState, chord: Chord, scope: Scope) {
        state
            .ui
            .pending_prefix
            .set(Some(PendingPrefix { chord, scope }));
        super::StatusUiController::update_status_info(state);
    }

    /// Takes the pending state out and cancels the wait (used to resolve the second stroke).
    /// `None` if not waiting.
    pub fn take(state: &WindowState) -> Option<PendingPrefix> {
        let pending = state.ui.pending_prefix.take();
        if pending.is_some() {
            super::StatusUiController::update_status_info(state);
        }
        pending
    }

    /// Cancels the wait if waiting (focus move, deactivation, a keystroke outside the list / tree).
    pub fn cancel(state: &WindowState) {
        let _ = Self::take(state);
    }

    /// Whether it is waiting.
    pub fn is_pending(state: &WindowState) -> bool {
        state.ui.pending_prefix.get().is_some()
    }
}
