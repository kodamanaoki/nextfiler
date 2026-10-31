//! Computing the total byte count of a local transfer (#1234).
//!
//! `IFileOperation` does not tell us the byte count, so we prepare the denominator that the
//! progress **ratio** is multiplied back by (for the ratio side, see
//! [`ProgressSink::bytes_for`]).
//!
//! **The computation starts without touching the file system at all.** [`ScanGuard::start`]
//! spawns a dedicated thread and returns immediately, and all I/O, including the top-level
//! `metadata`, is done on that thread. This is so that the caller (`transfer_items`) is not made
//! to wait even for one stat before proceeding to `PerformOperations()`; when the selection source
//! is SMB/UNC, that one call can take tens of seconds to return (#1198). Until the total is
//! settled, [`ScanStatus::Scanning`] is returned and the UI shows "Calculating".
//!
//! [`ProgressSink::bytes_for`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink

#[cfg(test)]
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The time allowed for the scan. Beyond it, the scan gives up and becomes
/// [`ScanStatus::Unavailable`].
///
/// The scan uses the same disk/line as the transfer itself, so continuing indefinitely would slow
/// the transfer itself. For a tree that does not finish even after this long, the denominator is
/// of little use for the remaining time even if it turns out later.
const SCAN_BUDGET: Duration = Duration::from_secs(30);

const STATE_SCANNING: u8 = 0;
const STATE_READY: u8 = 1;
const STATE_UNAVAILABLE: u8 = 2;

/// The state of the total byte count computation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStatus {
    /// Scanning. There is no denominator yet (the UI shows "Calculating").
    Scanning,
    /// The total byte count is settled (always 1 or more).
    Ready(u64),
    /// The total byte count cannot be produced. Besides a time budget overrun, an abort, and the
    /// failure to spawn the scan thread, **a total of 0 bytes** (a transfer of empty files only)
    /// also falls here. It is the same in that showing byte progress is meaningless, and the
    /// display is the same "no speed or remaining time" as before #904.
    Unavailable,
}

/// The total byte count computation for one transfer. Shared with [`ProgressSink`].
///
/// [`ProgressSink`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
#[derive(Debug)]
pub struct TotalBytesScan {
    total: AtomicU64,
    state: AtomicU8,
    abort: AtomicBool,
    /// The time at which the scan gives up. Seen by the scan thread **and the reader side**
    /// (see [`status`](Self::status)).
    deadline: Instant,
}

impl TotalBytesScan {
    /// Reads the current computation state. What the scan thread publishes goes through the
    /// Release store of `state`, so when `Ready` is observed the value of `total` is also seen as
    /// settled.
    ///
    /// **The deadline is checked on the reader side too.** If the scan thread is blocked in a
    /// single I/O call, it never reaches the budget check point itself (#1198: `read_dir` /
    /// `metadata` can take tens of seconds to return over a network). Relying only on the thread
    /// side's check would leave the display stuck on "Calculating" until the transfer ends.
    pub fn status(&self) -> ScanStatus {
        match self.state.load(Ordering::Acquire) {
            STATE_READY => ScanStatus::Ready(self.total.load(Ordering::Relaxed)),
            STATE_UNAVAILABLE => ScanStatus::Unavailable,
            _ if Instant::now() >= self.deadline => ScanStatus::Unavailable,
            _ => ScanStatus::Scanning,
        }
    }

    /// Tells a running scan to stop. The scan thread exits at the next check point.
    pub fn abort(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }

    fn scanning(deadline: Instant) -> Self {
        Self {
            total: AtomicU64::new(0),
            state: AtomicU8::new(STATE_SCANNING),
            abort: AtomicBool::new(false),
            deadline,
        }
    }

    /// Settles the scan result. 0 bytes is treated as `Unavailable`
    /// ([`ScanStatus::Unavailable`]).
    ///
    /// **A total that appears after the deadline is not used.** The mid-scan checks can only be
    /// placed "right after a call that can potentially block", and if that one call drags on, the
    /// scan runs to the end beyond the budget. By dropping it uniformly here, "give up after 30
    /// seconds" is kept in one place regardless of where it came from (the top-level stat / the
    /// recursive scan).
    fn settle(&self, total: Option<u64>) {
        match total {
            Some(total) if total > 0 && Instant::now() < self.deadline => {
                self.total.store(total, Ordering::Relaxed);
                self.state.store(STATE_READY, Ordering::Release);
            }
            _ => self.state.store(STATE_UNAVAILABLE, Ordering::Release),
        }
    }
}

/// A guard that holds the scan and aborts it when the transfer ends (whether by success, failure
/// or cancel).
///
/// Stopping on `Drop` is the point. The transfer body has several routes that exit through a
/// `return Err(..)` midway, and an explicit stop call would miss them.
pub struct ScanGuard {
    scan: Arc<TotalBytesScan>,
}

impl ScanGuard {
    /// Starts the total byte count computation. **This function does not touch the file system**
    /// (it only clones `srcs` and spawns a thread). This is so that the caller is not made to wait
    /// even for one stat before proceeding to `PerformOperations()`.
    pub fn start(srcs: &[PathBuf]) -> Self {
        let guard = Self::start_with_budget(srcs, SCAN_BUDGET, || {});
        #[cfg(test)]
        if let Some(waited) = SETTLE_BEFORE_TRANSFER.with(Cell::get) {
            guard.wait_until_settled();
            SETTLE_BEFORE_TRANSFER.with(|f| f.set(Some(waited + 1)));
        }
        guard
    }

    /// Waits until the scan leaves `Scanning` (for [`settle_scans_before_transfer`]). The upper
    /// limit is the time budget of the scan; once it passes, [`TotalBytesScan::status`] returns
    /// `Unavailable`.
    #[cfg(test)]
    fn wait_until_settled(&self) {
        while self.scan.status() == ScanStatus::Scanning {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// `before_scan` runs **right before the scan thread enters its first file system call**. In
    /// production it is an empty closure (zero cost), and it is the seam where a test puts a gate
    /// to observe, without a race, that "no stat has been done yet at the moment the caller
    /// returned".
    fn start_with_budget(
        srcs: &[PathBuf],
        budget: Duration,
        before_scan: impl FnOnce() + Send + 'static,
    ) -> Self {
        let scan = Arc::new(TotalBytesScan::scanning(deadline_from(budget)));
        let srcs = srcs.to_vec();
        let worker = Arc::clone(&scan);
        let spawned = std::thread::Builder::new()
            .name("total-bytes-scan".to_string())
            .spawn(move || {
                before_scan();
                let total = scan_total(&srcs, worker.deadline, &worker.abort);
                worker.settle(total);
            });
        if spawned.is_err() {
            scan.settle(None);
        }
        Self { scan }
    }

    /// The shared handle passed to [`ProgressSink`].
    ///
    /// [`ProgressSink`]: crate::infrastructure::local_filesystem::progress_sink::ProgressSink
    pub fn handle(&self) -> Arc<TotalBytesScan> {
        Arc::clone(&self.scan)
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        self.scan.abort();
    }
}

/// Builds a deadline from a budget. On saturation it falls to "expired" (a budget long enough to
/// reach the upper limit of [`Instant`] is never specified, but no `unwrap` is placed).
fn deadline_from(budget: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(budget).unwrap_or(now)
}

#[cfg(test)]
thread_local! {
    /// Whether the scans that this thread spawns are settled before proceeding to the transfer
    /// ([`settle_scans_before_transfer`]). `Some(n)` means "wait", and `n` is the number of scans
    /// waited for so far.
    static SETTLE_BEFORE_TRANSFER: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The guard returned by [`settle_scans_before_transfer`]. Dropping it restores the value from
/// before it was taken (even when nested, the outer setting is not erased when the inner one is
/// dropped).
#[cfg(test)]
pub(crate) struct SettleScansBeforeTransfer {
    prev: Option<usize>,
}

#[cfg(test)]
impl SettleScansBeforeTransfer {
    /// The number of scans on this thread whose settling was waited for since the guard was taken.
    ///
    /// A test asserts on this to confirm that **the seam actually took effect**. If
    /// `ScanGuard::start` moves to another thread, the thread-local does not reach it and the wait
    /// is skipped, returning to the race; but with no load the scan wins, so asserting on the
    /// result alone stays green and the problem goes unnoticed.
    pub(crate) fn waited(&self) -> usize {
        SETTLE_BEFORE_TRANSFER.with(Cell::get).unwrap_or(0)
    }
}

#[cfg(test)]
impl Drop for SettleScansBeforeTransfer {
    fn drop(&mut self) {
        SETTLE_BEFORE_TRANSFER.with(|f| f.set(self.prev));
    }
}

/// While the guard is held, [`ScanGuard::start`] on **this thread** waits for the scan to settle
/// before returning (#2312).
///
/// The production scan runs on a separate thread that does not make the transfer wait, so an
/// integration test of a real transfer that checks "it eventually reaches the total" becomes a
/// race between the scan thread's startup and the transfer. Under load, startup alone exceeded
/// 180ms, the scan lost to a transfer that finishes in about 100ms, and every notification stayed
/// `Calculating`. A test that looks at the ratio → real bytes mapping removes the race with this
/// (the switch away from `Calculating` is pinned by the unit tests of `progress_sink` with
/// `scanning_handle` / `settled_handle`). It is thread-local, so it does not affect other tests
/// running concurrently.
#[cfg(test)]
pub(crate) fn settle_scans_before_transfer() -> SettleScansBeforeTransfer {
    SettleScansBeforeTransfer {
        prev: SETTLE_BEFORE_TRANSFER.with(|f| f.replace(Some(0))),
    }
}

/// Builds a scanning handle on the spot (for the contract test of `bytes_for`). The states can be
/// arranged without spawning a scan thread, so the branches on the notification side can be
/// pinned regardless of scheduling.
#[cfg(test)]
pub(crate) fn scanning_handle() -> Arc<TotalBytesScan> {
    Arc::new(TotalBytesScan::scanning(deadline_from(SCAN_BUDGET)))
}

/// Builds a settled handle on the spot (`None` and 0 are [`ScanStatus::Unavailable`]).
#[cfg(test)]
pub(crate) fn settled_handle(total: Option<u64>) -> Arc<TotalBytesScan> {
    let scan = Arc::new(TotalBytesScan::scanning(deadline_from(SCAN_BUDGET)));
    scan.settle(total);
    scan
}

/// Computes the real total byte count of the transfer targets. An abort, a time budget overrun
/// and a miss at the top level give `None`.
///
/// **Call it only on the scan thread.** The top-level `metadata` is included here because that
/// one call can take tens of seconds to return on a remote (#1198). The caller is not made to
/// wait.
///
/// At the top level, links are **followed** (it is the evaluation of the item the user selected
/// itself, and if a junction is selected, `IFileOperation` carries its contents too). On the other
/// hand, **reparse points underneath are not followed** — following them would make the scan loop
/// forever and count the real entity twice. As a result, for a transfer that carries the contents
/// of the link target as well, the total is underestimated (the remaining time comes out shorter).
///
/// **The deadline and the abort are always checked right after a call that can block.**
/// `read_dir` / `file_type` / `metadata` can each take long to return over a network, and
/// thinning the checks by entry count would leave "a whole directory unchecked". `Instant::now()`
/// takes tens of nanoseconds, more than 2 orders of magnitude cheaper than the syscalls guarded
/// here.
fn scan_total(srcs: &[PathBuf], deadline: Instant, abort: &AtomicBool) -> Option<u64> {
    let mut total = 0u64;
    let mut dirs: Vec<PathBuf> = Vec::new();

    for src in srcs {
        let meta = std::fs::metadata(src).ok()?;
        if stop_now(abort, deadline) {
            return None;
        }
        if meta.is_dir() {
            dirs.push(src.clone());
        } else {
            total = total.saturating_add(meta.len());
        }
    }

    while let Some(dir) = dirs.pop() {
        if stop_now(abort, deadline) {
            return None;
        }
        let entries = std::fs::read_dir(&dir);
        if stop_now(abort, deadline) {
            return None;
        }
        let Ok(entries) = entries else {
            // A folder that cannot be read (permissions, etc.) is counted as 0 and the scan moves
            // on. The transfer side fails at the same place, so continuing the estimate is better
            // than discarding the whole total here.
            continue;
        };
        for entry in entries.flatten() {
            let file_type = entry.file_type();
            if stop_now(abort, deadline) {
                return None;
            }
            let Ok(file_type) = file_type else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                dirs.push(entry.path());
            } else {
                let meta = entry.metadata();
                if stop_now(abort, deadline) {
                    return None;
                }
                if let Ok(meta) = meta {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    Some(total)
}

fn stop_now(abort: &AtomicBool, deadline: Instant) -> bool {
    abort.load(Ordering::Relaxed) || Instant::now() >= deadline
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Creates a file of `size` bytes directly under `dir/`.
    fn write_file(dir: &std::path::Path, name: &str, size: usize) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, vec![7u8; size]).expect("write");
        path
    }

    /// A deadline ample for a scan.
    fn ample() -> Instant {
        deadline_from(Duration::from_secs(30))
    }

    #[test]
    fn plain_files_are_summed_without_descending() {
        // The equivalent of `total_bytes_of_files` of #904. The route where the top level is all
        // files.
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 300);
        let b = write_file(temp.path(), "b.bin", 700);
        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[a, b], ample(), &abort), Some(1000));
    }

    #[test]
    fn a_missing_top_level_item_yields_no_total() {
        // So that a total that cannot be produced is not confused with "0 bytes", a miss gives
        // None.
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("gone.bin");
        let present = write_file(temp.path(), "a.bin", 300);
        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[present, missing], ample(), &abort), None);
    }

    #[test]
    fn sums_every_file_in_the_tree() {
        // Build two levels of nesting to check that the scan is not cut off by depth.
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        let child = root.join("child");
        let grandchild = child.join("grandchild");
        fs::create_dir_all(&grandchild).expect("dirs");
        write_file(&root, "a.bin", 100);
        write_file(&child, "b.bin", 20);
        write_file(&grandchild, "c.bin", 3);
        // Also check at the same time an arrangement where plain files are mixed into the top
        // level.
        let plain = write_file(temp.path(), "plain.bin", 1000);

        let abort = AtomicBool::new(false);
        assert_eq!(scan_total(&[root, plain], ample(), &abort), Some(1123));
    }

    #[test]
    fn gives_up_when_the_budget_is_exhausted() {
        // A budget of 0 means "expired before even one entry is seen". This pins the rule itself
        // of giving up by time, not by a count limit.
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(false);
        assert_eq!(
            scan_total(&[root], deadline_from(Duration::ZERO), &abort),
            None
        );
    }

    #[test]
    fn stops_when_aborted() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let abort = AtomicBool::new(true);
        assert_eq!(scan_total(&[root], ample(), &abort), None);
    }

    #[test]
    fn settling_zero_bytes_is_unavailable() {
        // A transfer of empty files only. Showing byte progress with a total of 0 is meaningless.
        let scan = TotalBytesScan::scanning(deadline_from(SCAN_BUDGET));
        assert_eq!(scan.status(), ScanStatus::Scanning);
        scan.settle(Some(0));
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn settling_a_total_makes_it_readable() {
        let scan = TotalBytesScan::scanning(deadline_from(SCAN_BUDGET));
        scan.settle(Some(4096));
        assert_eq!(scan.status(), ScanStatus::Ready(4096));
    }

    #[test]
    fn a_scan_stuck_past_its_deadline_stops_claiming_to_be_calculating() {
        // If the scan thread blocks in a single I/O call, it never reaches the budget check point
        // and the state stays stuck at Scanning (#1198: one call over a network does not return
        // for tens of seconds). Unless the reader side checks the deadline too, the progress
        // dialog finishes the transfer still showing "Calculating".
        let scan = TotalBytesScan::scanning(deadline_from(Duration::ZERO));
        assert_eq!(scan.state.load(Ordering::Acquire), STATE_SCANNING);
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn a_total_that_arrives_after_the_deadline_is_not_used() {
        // If one call that can block drags on, the scan can run to the end beyond the budget no
        // matter how finely the mid-scan checks are placed. "Give up after 30 seconds" is kept
        // uniformly at settle time.
        let scan = TotalBytesScan::scanning(deadline_from(Duration::ZERO));
        scan.settle(Some(4096));
        assert_eq!(scan.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn starting_a_scan_touches_no_filesystem() {
        // `start()` spawns a thread and returns immediately, and does not run even the top-level
        // stat on the caller's thread. If this goes back to synchronous, one SMB stat makes
        // `PerformOperations()` wait tens of seconds (#1198).
        //
        // **Observe after stopping the worker at a gate.** Looking directly at "it should be
        // Scanning right after `start()`" could fail depending on the scheduler even with a
        // correct implementation, since it would be no surprise for the worker to finish
        // `metadata` first and become `Unavailable`.
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("gone.bin");
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let guard = ScanGuard::start_with_budget(&[missing], SCAN_BUDGET, move || {
            let _ = reached_tx.send(());
            let _ = release_rx.recv();
        });
        let handle = guard.handle();

        // Look at the state after confirming that the worker is stopped just before touching the
        // file system. The timeout is not a means of synchronization; it is insurance so that an
        // implementation without a worker (= a regression) fails instead of hanging.
        reached_rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the scan thread did not reach the gate");
        assert_eq!(
            handle.status(),
            ScanStatus::Scanning,
            "start() touched the file system on the caller's thread"
        );

        let _ = release_tx.send(());
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn plain_files_settle_to_the_summed_total() {
        // The observation point for waiting for the scan thread to finish is the state itself (not
        // a fixed sleep).
        let temp = TempDir::new().expect("temp");
        let a = write_file(temp.path(), "a.bin", 512);
        let guard = ScanGuard::start(&[a]);
        let handle = guard.handle();
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.status(), ScanStatus::Ready(512));
    }

    #[test]
    fn a_tree_that_cannot_be_scanned_in_time_falls_back_to_unavailable() {
        // Spawn the scan thread with a budget of 0. This checks that **the scan thread itself**
        // gives up and settles (the reader side's deadline check also yields Unavailable, so
        // waiting on `status()` would pass vacuously).
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");
        write_file(&root, "a.bin", 100);

        let guard = ScanGuard::start_with_budget(&[root], Duration::ZERO, || {});
        let handle = guard.handle();
        while handle.state.load(Ordering::Acquire) == STATE_SCANNING {
            std::thread::yield_now();
        }
        assert_eq!(handle.state.load(Ordering::Acquire), STATE_UNAVAILABLE);
        assert_eq!(handle.status(), ScanStatus::Unavailable);
    }

    #[test]
    fn dropping_the_guard_aborts_the_scan() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("tree");
        fs::create_dir(&root).expect("dir");

        let guard = ScanGuard::start(&[root]);
        let handle = guard.handle();
        drop(guard);
        assert!(
            handle.abort.load(Ordering::Relaxed),
            "dropping the guard did not tell the scan to abort"
        );
    }
}
