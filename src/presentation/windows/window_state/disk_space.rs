//! The acquisition state of the status bar's free disk space (#680 / #1192).
//!
//! # Do not query on the UI thread (measured)
//!
//! `GetDiskFreeSpaceExW` is not always fast. On a real mapped network drive (`\\NAS\Share` assigned
//! to `L:`) **5,841ms was measured while connected and cold** (warm is 1ms, a local fixed disk is
//! 0ms). What [`local_disk_query_path`] lets through is anything under a drive letter
//! (`std::path::Prefix::Disk`), and **mapped network drives are included here**.
//!
//! The status bar update ([`StatusUiController::update_status_bar`]) is called from about 28
//! places — navigation completion, file operation completion, directory-watcher change
//! notifications, etc. — so querying synchronously would freeze the app for several seconds just by
//! moving to a cold `L:\...` (#1192). So the query is sent to a background thread with
//! [`spawn_disk_free_total`], and **the UI thread does not wait**.
//!
//! # Showing it late
//!
//! In exchange for not waiting, the result is returned to the UI thread on completion as
//! `AppMessage::DiskSpaceProbed` and put on the display there (the drive bar, #881, only needs to
//! "read the cache on the next user operation", but the status bar must show right on the spot
//! after navigation, so the return notification is needed). The capacity is not a value that
//! changes by the second, so showing it one beat late causes no trouble.
//!
//! # Do not make it flicker
//!
//! The displayed value is discarded **only when the drive changes** ([`refresh_with`]). If it were
//! erased and re-shown on every folder move within the same drive, a slow drive would repeat
//! "the capacity disappears and comes back". Conversely, if it were kept when moving to another
//! drive, it would show **another drive's number**, so it is always discarded then.
//!
//! The query target is **the current path itself**, not rounded to the drive root.
//! `GetDiskFreeSpaceExW` looks at the volume that contains the given path, so for a directory mount
//! point (another volume mounted at `C:\mnt\data`), rounding would give the capacity of a different
//! volume.
//!
//! [`local_disk_query_path`]: crate::presentation::utils::local_disk_query_path
//! [`spawn_disk_free_total`]: crate::presentation::utils::spawn_disk_free_total
//! [`StatusUiController::update_status_bar`]: super::StatusUiController::update_status_bar

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The state of the free disk space shown on the status bar.
#[derive(Default)]
pub struct DiskSpaceState {
    /// The `(free, total)` bytes being displayed. `None` when not yet obtained or for an
    /// unsupported FS (UNC/cloud/pseudo FS).
    pub value: Option<(u64, u64)>,
    /// Which drive [`Self::value`] belongs to (a root such as `C:\`). Held only to discard the old
    /// number when the drive changes.
    drive: Option<PathBuf>,
    /// The paths being queried. A mark so as not to spawn duplicate workers for the same path.
    ///
    /// Directory-watcher change notifications (`dir_watcher_controller`) arrive in a burst for
    /// folders with many updates on a network. Without the mark, on a drive of the 5.8-second class
    /// threads waiting on the same `GetDiskFreeSpaceExW` would pile up without limit.
    in_flight: Arc<Mutex<HashSet<PathBuf>>>,
}

/// A claim ticket representing one query in progress. **The mark comes off on `Drop`.**
///
/// It is not made an explicit "lower the mark" call so that it is reliably lowered even when the
/// thread could not be spawned (a `Builder::spawn` failure). If it were missed, that path would
/// never be queried again.
pub(crate) struct ProbeTicket {
    query: PathBuf,
    in_flight: Arc<Mutex<HashSet<PathBuf>>>,
}

impl ProbeTicket {
    /// The path being queried. Also the check key when returning the result.
    pub(crate) fn query(&self) -> &Path {
        &self.query
    }
}

impl Drop for ProbeTicket {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.query);
        }
    }
}

/// The root of the drive that contains `path` (`C:\Users\foo` → `C:\`).
///
/// Used only to decide which drive the displayed value is treated as belonging to (the query itself
/// is not rounded by this).
fn drive_root(path: &Path) -> PathBuf {
    path.ancestors()
        .last()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

/// Switches the display target to `query` and, if needed, entrusts the background query to `spawn`
/// (**does not wait for the result**).
///
/// `query` is the local disk's query target (the result of [`local_disk_query_path`]). `None` is a
/// place that shows no capacity (UNC/cloud/archive/pseudo FS), and the displayed value is discarded
/// along with it.
///
/// `spawn` is called only when a query is actually started, and is not called if the same path is
/// already being queried. The [`ProbeTicket`] it is given must be dropped on completion (or when
/// the thread could not be spawned).
///
/// [`local_disk_query_path`]: crate::presentation::utils::local_disk_query_path
pub(crate) fn refresh_with(
    state: &mut DiskSpaceState,
    query: Option<PathBuf>,
    spawn: impl FnOnce(ProbeTicket),
) {
    let Some(query) = query else {
        state.value = None;
        state.drive = None;
        return;
    };

    // When moving to another drive, discard the previous number. For a move within the same drive,
    // keep it and update.
    let root = drive_root(&query);
    if state.drive.as_deref() != Some(root.as_path()) {
        state.value = None;
        state.drive = Some(root);
    }

    let is_new = state
        .in_flight
        .lock()
        .map(|mut set| set.insert(query.clone()))
        .unwrap_or(false);
    if !is_new {
        return;
    }
    spawn(ProbeTicket {
        query,
        in_flight: Arc::clone(&state.in_flight),
    });
}

/// Takes the result of a background query into the display. Returns `true` if taken in (the caller
/// redraws).
///
/// `current` is the **current** query target. If we moved during the query, the result is discarded
/// (that is already a different place, so putting the late-returning number on would show a
/// capacity unrelated to where we are now). A new query is running at the destination, so the
/// correct value will be brought by that one.
pub(crate) fn apply(
    state: &mut DiskSpaceState,
    query: &Path,
    value: Option<(u64, u64)>,
    current: Option<&Path>,
) -> bool {
    if current != Some(query) {
        return false;
    }
    state.value = value;
    state.drive = Some(drive_root(query));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// The caller (the UI thread) is not made to wait even on a slow drive. The main point of this
    /// Issue (#1192).
    ///
    /// A cold mapped network drive on a real machine takes 5.8 seconds. That is imitated by a wait
    /// on the `spawn` side, and we check that `refresh_with` itself returns immediately and only
    /// the result arrives later. The wait is received through a **completion notification**, not a
    /// sleep.
    #[test]
    fn refresh_does_not_wait_for_a_slow_drive() {
        const SLOW: Duration = Duration::from_millis(600);
        let mut state = DiskSpaceState::default();
        let (tx, rx) = mpsc::channel();

        let started = Instant::now();
        refresh_with(&mut state, Some(p(r"L:\work")), move |ticket| {
            std::thread::Builder::new()
                .spawn(move || {
                    std::thread::sleep(SLOW);
                    let query = ticket.query().to_path_buf();
                    drop(ticket);
                    let _ = tx.send(query);
                })
                .expect("the worker should spawn");
        });
        let elapsed = started.elapsed();
        assert!(
            elapsed < SLOW / 2,
            "it waited for the slow query: {elapsed:?}"
        );

        let answered = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the result should arrive later");
        assert_eq!(answered, p(r"L:\work"));
    }

    /// Queries for the same path are narrowed to one at a time. Directory-watcher change
    /// notifications arrive in a burst, so without narrowing, threads would pile up without limit
    /// on a slow drive.
    #[test]
    fn a_second_probe_for_the_same_path_is_not_started() {
        let mut state = DiskSpaceState::default();
        let mut ticket = None;
        refresh_with(&mut state, Some(p(r"L:\work")), |t| ticket = Some(t));
        assert!(ticket.is_some(), "the first one is started");

        let mut second = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| second = true);
        assert!(
            !second,
            "a second one was started for the same path in progress"
        );

        // A different path can be started independently (even another folder within the same drive
        // has a different query target).
        let mut other = false;
        refresh_with(&mut state, Some(p(r"L:\other")), |_| other = true);
        assert!(other, "it suppressed even a different path");

        // Once finished (= the claim ticket is dropped), the same path can be queried again.
        drop(ticket);
        let mut again = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| again = true);
        assert!(again, "it cannot resume after completion");
    }

    /// No mark remains even when the thread could not be spawned. If one remained, that path would
    /// never be queried again.
    #[test]
    fn a_dropped_ticket_releases_the_mark() {
        let mut state = DiskSpaceState::default();
        // `spawn` receives the claim ticket and drops it without doing anything = the case where
        // `Builder::spawn` failed.
        refresh_with(&mut state, Some(p(r"L:\work")), |_ticket| {});

        let mut again = false;
        refresh_with(&mut state, Some(p(r"L:\work")), |_| again = true);
        assert!(
            again,
            "the mark of the query that could not be started remains"
        );
    }

    /// A move within the same drive does not discard the displayed value (prevents it from
    /// disappearing and coming back on a slow drive).
    #[test]
    fn moving_within_the_same_drive_keeps_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"L:\work"))
        ));

        refresh_with(&mut state, Some(p(r"L:\work\sub")), |_| {});
        assert_eq!(
            state.value,
            Some((10, 20)),
            "the display disappeared on a move within the same drive"
        );
    }

    /// Moving to another drive discards the displayed value. If kept, it would show **another
    /// drive's number**.
    #[test]
    fn moving_to_another_drive_drops_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"C:\Users")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"C:\Users"),
            Some((10, 20)),
            Some(&p(r"C:\Users"))
        ));

        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert_eq!(state.value, None, "another drive's capacity remains");
    }

    /// Moving to a place that shows no capacity (cloud/UNC/pseudo FS) discards the displayed value
    /// as well.
    #[test]
    fn a_non_disk_location_clears_everything() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"C:\Users")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"C:\Users"),
            Some((10, 20)),
            Some(&p(r"C:\Users"))
        ));

        let mut spawned = false;
        refresh_with(&mut state, None, |_| spawned = true);
        assert_eq!(state.value, None);
        assert!(
            !spawned,
            "a worker was spawned although there is no query target"
        );
    }

    /// If we moved during the query, the result is discarded. Do not show a capacity unrelated to
    /// where we are now.
    #[test]
    fn a_result_from_a_place_we_left_is_discarded() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});

        let applied = apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"C:\Users")),
        );
        assert!(
            !applied,
            "the result of an old query was adopted after moving"
        );
        assert_eq!(state.value, None);
    }

    /// If the acquisition failed (`None` was returned), the display is cleared too. If it merely
    /// did not update, it would keep showing the old number of a disconnected network drive.
    #[test]
    fn a_failed_probe_clears_the_displayed_value() {
        let mut state = DiskSpaceState::default();
        refresh_with(&mut state, Some(p(r"L:\work")), |_| {});
        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            Some((10, 20)),
            Some(&p(r"L:\work"))
        ));

        assert!(apply(
            &mut state,
            &p(r"L:\work"),
            None,
            Some(&p(r"L:\work"))
        ));
        assert_eq!(
            state.value, None,
            "the old capacity remains after a failed acquisition"
        );
    }
}
