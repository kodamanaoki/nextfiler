//! The progress state of the existence check (#552) of the displayed folder (#1198).
//!
//! # Do not check on the UI thread (measured)
//!
//! An external deletion at a level above the parent cannot be detected by watching (the
//! parent_watcher of #536/#552), so whether the displayed folder is still there is checked with a
//! **`WM_TIMER` of a 1-second period**. Because this check was `Path::exists()` (=
//! `std::fs::metadata` = opening a handle with `CreateFileW`), the UI thread froze periodically for
//! as long as a network drive was displayed (#1198).
//!
//! In a measurement hitting a real mapped network drive (`\\NAS\Share` assigned to `L:`) 25 times
//! at 1-second intervals, where it is normally 2 to 3ms it blocked periodically for **13.5s / 20.4s
//! / 27.3s / 47.6s**. The control, a local fixed disk, does not stall.
//!
//! So the check is lightened in two stages:
//!
//! - The judgment itself goes to [`path_presence`] (`GetFileAttributesW`; under 1ms for every
//!   sample in the same measurement).
//! - The periodic timer's route is **sent to a background thread, and the UI thread does not
//!   wait**. The result comes back as `AppMessage::FolderExistenceProbed`.
//!
//! # Do not let them pile up
//!
//! On a slow drive the check takes longer than the 1-second period. Without a mark, threads that
//! merely wait would pile up without limit, so **only one per pane** is allowed ([`begin_probe`]).
//! The key is the pane rather than the path because the unit of fallback is the pane, and throwing
//! a second one at a pane that moved elsewhere during the check is wasted.
//!
//! [`path_presence`]: crate::presentation::utils::path_presence

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// The progress state of the displayed folder's existence check. It holds no value that appears in
/// the display (the result is used for the fallback immediately).
#[derive(Default)]
pub struct FolderExistenceState {
    /// The panes being checked. A mark so as not to spawn duplicate workers for the same pane.
    in_flight: Arc<Mutex<HashSet<usize>>>,
    /// The panes of requests that **could not be started** because they were blocked by a check in
    /// progress (#1310 review P2).
    ///
    /// A local path with a periodic timer can pick it up again in the next second, so no mark is
    /// needed. An FS with no watching has only "the one time right after the listing ends" as its
    /// chance, so unless the request rejected there is remembered, **it can never be checked
    /// again**. It is picked up again when the claim ticket frees up (when the result is received).
    pending: Arc<Mutex<HashSet<usize>>>,
}

/// A claim ticket representing one check in progress. **The mark comes off on `Drop`.**
///
/// It is not made an explicit "lower the mark" call so that it is reliably lowered even when the
/// thread could not be spawned (a `Builder::spawn` failure). If it were missed, that pane would
/// never be checked again.
pub(crate) struct ExistenceTicket {
    pane_index: usize,
    in_flight: Arc<Mutex<HashSet<usize>>>,
}

impl Drop for ExistenceTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.pane_index);
        }
    }
}

/// Calls `spawn` if the check for `pane_index` can be started (**does not wait for the result**).
///
/// If a check for the same pane is already in progress, `spawn` is not called. The
/// [`ExistenceTicket`] it is given must be dropped on completion (or when the thread could not be
/// spawned).
pub(crate) fn begin_probe(
    state: &FolderExistenceState,
    pane_index: usize,
    spawn: impl FnOnce(ExistenceTicket),
) {
    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(pane_index))
        .unwrap_or(false);
    if !is_new {
        return;
    }
    spawn(ExistenceTicket {
        pane_index,
        in_flight: Arc::clone(&state.in_flight),
    });
}

/// Whether the check for `pane_index` is in progress.
///
/// An entry point for observing in tests that "the check **did not happen**". The mark is raised by
/// [`begin_probe`] on the calling thread and does not come off until the worker drops the claim
/// ticket, so if the worker is kept waiting, "happened / did not happen" can be told apart without
/// a race (a judgment that does not wait for arrival on a channel turns green only on a fast
/// machine).
#[cfg(test)]
pub(crate) fn is_in_flight(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .in_flight
        .lock()
        .map(|set| set.contains(&pane_index))
        .unwrap_or(false)
}

/// Remembers a check request that could not be started (#1310 review P2).
pub(crate) fn mark_pending(state: &FolderExistenceState, pane_index: usize) {
    if let Ok(mut set) = state.pending.lock() {
        set.insert(pane_index);
    }
}

/// Takes out the remembered request **only once**. If true, the caller starts the check again.
pub(crate) fn take_pending(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .pending
        .lock()
        .map(|mut set| set.remove(&pane_index))
        .unwrap_or(false)
}

/// Whether a request that could not be started is remembered (an observation point for tests).
#[cfg(test)]
pub(crate) fn is_pending(state: &FolderExistenceState, pane_index: usize) -> bool {
    state
        .pending
        .lock()
        .map(|set| set.contains(&pane_index))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_probe_spawns_once_per_pane_until_ticket_drops() {
        let state = FolderExistenceState::default();
        let mut held = None;

        // The first one starts. Keep holding the claim ticket = checking.
        let mut spawned = 0;
        begin_probe(&state, 0, |t| {
            spawned += 1;
            held = Some(t);
        });
        assert_eq!(spawned, 1);

        // A second one for the same pane does not start.
        let mut spawned2 = 0;
        begin_probe(&state, 0, |_| spawned2 += 1);
        assert_eq!(spawned2, 0);

        // A different pane starts independently.
        let mut spawned3 = 0;
        begin_probe(&state, 1, |_| spawned3 += 1);
        assert_eq!(spawned3, 1);

        // Dropping the claim ticket lowers the mark, and the same pane can be checked again.
        drop(held);
        let mut spawned4 = 0;
        begin_probe(&state, 0, |_| spawned4 += 1);
        assert_eq!(spawned4, 1);
    }
}
