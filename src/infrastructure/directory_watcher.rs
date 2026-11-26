//! Non-recursive file watching of a local folder (Issue #536 / improvement candidate theme 2,
//! T2-1 to T2-3).
//!
//! One dedicated thread per folder runs an overlapped [`ReadDirectoryChangesW`], and when it
//! detects a change made outside (Explorer, other processes) it calls the `on_change` closure the
//! caller passed. How the UI is notified (building and posting an `AppMessage`) is the
//! presentation side's responsibility; this module does not know `WM_APP` (#685). With
//! `events = None` it does not parse the content of the change and conveys only that "something
//! changed" (a buffer overflow = `ReadDirectoryChangesW` returning 0 bytes is likewise
//! aggregated into one notification). What to do on receiving that notification is up to the
//! caller; its only current user is the parent-directory watch that detects the deletion /
//! rename of the displayed folder itself (#552). The receiving side uses it as a trigger for an
//! existence check.
//!
//! The only target is a local directory that has a real entity ([`VirtualPath::Physical`]). The
//! opening of the watch handle (`CreateFileW`) is done on the worker thread (#1214). On a network
//! drive the open can take tens of seconds to return, and opening on the calling thread (UI) would
//! freeze the UI right after navigation, tab switching or tree expansion. Therefore the return of
//! [`DirectoryWatcher::new`] only means "the arming of the watch has been started", and an open
//! failure (a path with no real entity, etc.) shows up as [`DirectoryWatch::wait_until_armed`]
//! returning `false` (and no events arriving); the worker retries the open while waiting for the
//! stop request, and recovers by itself from a transient failure (a network outage, etc.). To stop,
//! [`Drop`] fires the stop event, and the worker thread reliably carries out `CancelIoEx` →
//! releasing the handle → ending the thread (no handle leak). `Drop` itself does not wait for the
//! worker (so the UI is not dragged in even if the worker is blocked in the open).
//!
//! # Collecting what changed (Issue #548 / #549)
//!
//! A caller that needs to know "which entry changed how" (the differential update of the list
//! #548, the differential update of the tree #549) passes `events`
//! (`Arc<Mutex<Vec<FsEvent>>>`). The worker thread then parses `FILE_NOTIFY_INFORMATION` and
//! accumulates normalized [`FsEvent`]s (including rename pairing) carrying the base names directly
//! under the watch root into the queue. On receiving a notification, the receiving side drains
//! the queue and applies the differences by kind. On a buffer overflow it puts in `Overflow`,
//! prompting the receiving side to do a full re-enumeration. With `events = None` (currently only
//! the parent-directory watch #552) it does not parse and notifies only "changed". The default is
//! a non-recursive watch with `bWatchSubtree=FALSE`, and the tree avoids the cost of a recursive
//! watch by placing a shallow watch on each expanded node. The `subtree` argument of
//! [`DirectoryWatcher::new`] can also place a recursive watch with `bWatchSubtree=TRUE` (#2250 M1;
//! for callers that need changes of the whole subtree, such as following a search results view).
//! A recursive watch enlarges the receive buffer to 64 KiB (matching the limit, because
//! `ReadDirectoryChangesW` over a network share gives `ERROR_INVALID_PARAMETER` for a buffer
//! longer than that). Non-recursive stays at 4 KiB as before.
//!
//! [`VirtualPath::Physical`]: crate::domain::virtual_path::VirtualPath::Physical

use crate::domain::watcher::{DirectoryWatch, FsEvent};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// The debounce window that gathers additional changes after a change is detected. If changes
/// continue within the window it is extended, and one notification is sent only after things
/// settle. It converges a large number of changes (bulk copy / delete) and overflow into one full
/// re-enumeration. Debouncing is concentrated only on this worker thread side.
///
/// The length of the window is passed by the caller to [`DirectoryWatcher::new`] (#1375; the
/// default and the clamp are held by `WatchTuning` in the application layer). The worker uses the
/// received value as it is and does not know the settings. The timeout of
/// `WaitForMultipleObjects` is in milliseconds, so it is lowered to `u32` by a saturating
/// conversion.
fn debounce_timeout_ms(debounce: Duration) -> u32 {
    debounce.as_millis().min(u128::from(u32::MAX - 1)) as u32
}

/// The retry interval (milliseconds, #1214) when opening the watch handle fails.
///
/// With the open made asynchronous, a failure cannot be observed from the caller (`new()` returns
/// `Ok`), and because of the caller's "do not re-attach for the same path" guard it is not retried
/// by a refresh either. In place of the recovery route of the synchronous-open era — `Err` →
/// fallback to no watch → retry on every refresh — the worker itself takes on recovery by retrying
/// while waiting for the stop request (PR#1218 review P2). A return from a transient network
/// outage or inaccessibility is picked up at this interval. For a path that can never be opened
/// the retry continues too, but the lifetime of the watch is managed by the caller, and it is
/// stopped by being `Drop`ped on leaving the navigation, collapsing, or deleting the pane.
const REOPEN_RETRY_MS: u32 = 2000;

/// The notification kinds to watch. Create / delete / rename (FILE_NAME, DIR_NAME), size,
/// modification time and attributes.
const NOTIFY_FILTER: windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE =
    windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE(
        FILE_NOTIFY_CHANGE_FILE_NAME.0
            | FILE_NOTIFY_CHANGE_DIR_NAME.0
            | FILE_NOTIFY_CHANGE_SIZE.0
            | FILE_NOTIFY_CHANGE_LAST_WRITE.0
            | FILE_NOTIFY_CHANGE_ATTRIBUTES.0,
    );

/// The state that rendezvouses on the result of arming (the worker's first issue of
/// `ReadDirectoryChangesW`) (#1155). `None` = undecided, `Some(true)` = issued successfully
/// (later changes are subject to detection), `Some(false)` = could not issue, so the watch did not
/// start. So that the waiting side is not stuck until the timeout expires, a failure is always
/// published too.
type ArmState = Arc<(Mutex<Option<bool>>, Condvar)>;

/// Settles the arming result only once and wakes the waiting side. On a re-issue (the second and
/// later iterations of the loop) it is already settled, so nothing is done.
fn publish_arm_result(armed: &ArmState, ok: bool) {
    let (lock, cv) = &**armed;
    if let Ok(mut state) = lock.lock()
        && state.is_none()
    {
        *state = Some(ok);
        cv.notify_all();
    }
}

/// The handle that holds the watch thread of one folder (non-recursive by default, recursive with
/// `subtree=true`). It is reliably stopped by `Drop`.
///
/// `Send` / `Sync` are left to **automatic derivation** (#2044). That is why `stop_event` is held
/// as an `isize` rather than a `HANDLE`: `SetEvent` is thread-safe, and the thread takes
/// ownership of the handle and releases it, self-contained inside. By not writing an
/// `unsafe impl`, adding a field that is not `Send` produces a diagnostic at the impl site of
/// `DirectoryWatch: Send`.
pub struct DirectoryWatcher {
    /// The manual-reset event that tells the worker thread to stop (the raw handle is held as an
    /// `isize`).
    stop_event: isize,
    thread: Option<JoinHandle<()>>,
    /// Whether the worker has finished issuing the watch request (the observation point of
    /// [`DirectoryWatch::wait_until_armed`], #1155).
    armed: ArmState,
}

// Connected to the capability abstraction as a running handle (#693). `Drop` takes care of
// stopping.
impl DirectoryWatch for DirectoryWatcher {
    /// The worker thread is alive unless it has finished (#2250). When the watched folder
    /// disappears, the worker leaves the loop and ends (#572). While retrying the open (#1214) it
    /// is treated as alive.
    fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Waits until the worker thread finishes issuing `ReadDirectoryChangesW` (= arming is
    /// complete) (#1155).
    ///
    /// `new()` returns at the point the thread is started, so a change made right after the
    /// return falls before the issue and is missed. A caller that wants to close this window
    /// waits here before making the change. If the issue failed and the watch did not start, it
    /// returns `false` without waiting for the timeout.
    fn wait_until_armed(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.armed;
        // The deadline is held as elapsed time, not as an addition to an Instant (which panics on
        // overflow).
        let start = Instant::now();
        let Ok(mut state) = lock.lock() else {
            return false;
        };
        while state.is_none() {
            let Some(remaining) = timeout.checked_sub(start.elapsed()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let Ok((next, _)) = cv.wait_timeout(state, remaining) else {
                return false;
            };
            state = next;
        }
        state.unwrap_or(false)
    }
}

impl DirectoryWatcher {
    /// Starts watching the `path` folder (with `subtree=true`, a recursive watch equivalent to
    /// `bWatchSubtree`). On detecting a change (when the debounce expires) it calls the `on_change`
    /// callback. `on_change` is expected to be a closure that builds an `AppMessage` on the
    /// presentation side and posts it to the UI thread (infra does not know WM_APP).
    ///
    /// - `events`: when `Some`, changes are normalized to [`FsEvent`] (including rename pairing)
    ///   and accumulated in the queue (list differential update #548, tree differential update
    ///   #549). With `None` it does not parse and only notifies, and what happens after the
    ///   notification is up to the caller (the only current user is the parent-directory watch
    ///   #552, where the receiving side uses it as a trigger to check the existence of the
    ///   displayed folder itself).
    ///
    /// **The calling thread does not touch the file system (#1214).** The opening of the watch
    /// handle (`CreateFileW`) is done on the worker thread. On a network drive the open can take
    /// tens of seconds to return, and opening on the UI thread (the only caller) freezes it right
    /// after a user operation. For this reason the return only means "arming has been started",
    /// and it returns `Ok` even when the handle cannot be opened (a path with no real entity,
    /// inaccessible). An open failure shows up as [`DirectoryWatch::wait_until_armed`] returning
    /// `false` (and no events arriving), and the worker keeps trying to recover by retrying at the
    /// [`REOPEN_RETRY_MS`] interval. `Err` is only for a failure to create the thread / event
    /// (resource exhaustion).
    pub fn new(
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
        subtree: bool,
    ) -> windows::core::Result<Self> {
        // The watch handle is opened with `CreateFileW` (kernel32), so `\\?\` is attached. Without
        // it only a folder beyond `MAX_PATH` **cannot be opened, keeps retrying, and the watch
        // never starts** (#1327). The target is an existing folder being displayed, so it goes
        // through `existing_item_wide` — with the default conversion a folder with an abnormal name
        // would **watch the neighboring folder** (#1719).
        let wide = crate::infrastructure::win32_path::existing_item_wide(path);
        let path_for_log = path.to_path_buf();

        // The manual-reset event for stopping. Drop calls SetEvent on it, and the thread leaves its
        // wait.
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        let stop_raw = stop_event.0 as isize;

        let armed: ArmState = Arc::new((Mutex::new(None), Condvar::new()));
        let armed_worker = armed.clone();
        let thread = std::thread::Builder::new()
            .name("nf-dir-watch".to_string())
            .spawn(move || {
                watch_loop(
                    wide,
                    path_for_log,
                    stop_raw,
                    on_change,
                    events,
                    armed_worker,
                    LoopSettings {
                        debounce_ms: debounce_timeout_ms(debounce),
                        subtree,
                    },
                );
            });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(stop_event);
                }
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    format!("failed to spawn watcher thread: {e}"),
                ));
            }
        };

        Ok(Self {
            stop_event: stop_raw,
            thread: Some(thread),
            armed,
        })
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        // Fire the stop event → the thread aborts the pending IO with CancelIoEx, releases the
        // handle and ends.
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut _));
        }
        let stop_raw = self.stop_event;
        let Some(t) = self.thread.take() else {
            unsafe {
                let _ = CloseHandle(HANDLE(stop_raw as *mut _));
            }
            return;
        };
        // The join is not awaited here (the calling thread = UI) but left to a dedicated reaper
        // thread (#1214). If the worker is blocked in `CreateFileW` (tens of seconds on a network
        // drive) when a re-attach `Drop`s it, a synchronous join merely moves the UI stall from
        // "attaching" to "stopping the old watch". The stop event is closed after the worker's end
        // has been seen. If the worker itself closed it, there would be a race in which, after a
        // natural end (deletion of the watched target, etc.) closed it, a later Drop would call
        // SetEvent on a reused handle value; only this reaper thread, which can confirm the join
        // is done, can close it safely.
        let reaper = std::thread::Builder::new()
            .name("nf-dir-watch-reaper".to_string())
            .spawn(move || {
                let _ = t.join();
                unsafe {
                    let _ = CloseHandle(HANDLE(stop_raw as *mut _));
                }
            });
        // If the reaper thread cannot be created (resource exhaustion), the worker has already had
        // the stop event fired, so it releases the directory / IO handles by itself and ends. We
        // proceed accepting only the leak of one stop event (falling to a synchronous join here
        // would bring back the UI stall above).
        if let Err(e) = reaper {
            log::warn!("Failed to spawn watcher reaper thread (stop event leaked): {e}");
        }
    }
}

/// The watch settings handed over in full to the worker (the debounce window of #1375, the
/// recursion setting of #2250).
#[derive(Clone, Copy)]
struct LoopSettings {
    /// The debounce window (milliseconds, already converted by saturation in
    /// [`debounce_timeout_ms`]).
    debounce_ms: u32,
    /// Whether it is `bWatchSubtree` (a recursive watch). The receive buffer length is also decided
    /// by this.
    subtree: bool,
}

/// The worker thread body. It opens and owns the watch handle itself, and releases it together
/// with the IO event at the end.
fn watch_loop(
    wide: Vec<u16>,
    path: std::path::PathBuf,
    stop_raw: isize,
    on_change: Box<dyn Fn() + Send + 'static>,
    events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    armed: ArmState,
    settings: LoopSettings,
) {
    let LoopSettings {
        debounce_ms,
        subtree,
    } = settings;
    let stop_event = HANDLE(stop_raw as *mut _);

    // The directory handle is overlapped + BACKUP_SEMANTICS (required to open a directory). The
    // share mode is taken wide so that other processes can read, write and delete during the
    // watch. It is opened here, not on the calling thread (UI) (#1214): on a network drive the
    // open can take tens of seconds to return.
    //
    // While it cannot be opened, it keeps retrying while waiting for the stop request (PR#1218
    // review P2). A failure cannot be observed from the caller and no re-attach happens, so
    // recovery from a transient network outage and the like is handled here. A failure of the
    // first attempt is settled as an arming failure (the observation point of #1155 keeps "whether
    // the first arming succeeded", and is not overturned here even if recovery follows after it is
    // settled. Recovery shows up as events beginning to arrive).
    let mut first_attempt = true;
    let dir = loop {
        match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        } {
            Ok(h) => break h,
            Err(e) => {
                if first_attempt {
                    log::warn!("Failed to open watch handle for {path:?} (will retry): {e}");
                    publish_arm_result(&armed, false);
                    first_attempt = false;
                }
                // Wait out the interval while waiting for the stop event. It can leave at once even
                // during a Drop.
                if unsafe { WaitForSingleObject(stop_event, REOPEN_RETRY_MS) } == WAIT_OBJECT_0 {
                    return;
                }
            }
        }
    };

    // The completion of the open and the stop request (Drop) can race. If a stop was requested
    // while `CreateFileW` was blocked or right after the timeout of the retry wait, wind down here
    // without issuing the watch I/O. This is a reduction, not a guarantee (if the request comes
    // right after this check, the I/O already issued is wound down as before by the stop
    // observation → `CancelIoEx` in the loop below).
    if unsafe { WaitForSingleObject(stop_event, 0) } == WAIT_OBJECT_0 {
        publish_arm_result(&armed, false);
        unsafe {
            let _ = CloseHandle(dir);
        }
        return;
    }

    // The auto-reset event for overlapped completion. It is reset automatically after
    // WaitForMultipleObjects.
    let io_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(_) => {
            // The watch does not start. Settle the failure so the waiting side is not made to wait
            // until the timeout expires.
            publish_arm_result(&armed, false);
            unsafe {
                let _ = CloseHandle(dir);
            }
            return;
        }
    };

    // FILE_NOTIFY_INFORMATION must be aligned to a DWORD boundary, so it is allocated as a u32
    // buffer. Non-recursive is 4 KiB. A recursive watch (subtree=true) picks up changes of the
    // whole subtree, so to avoid misses (Overflow → full re-enumeration) it is enlarged to 64 KiB.
    // `ReadDirectoryChangesW` over a network share gives `ERROR_INVALID_PARAMETER` for a buffer
    // length beyond 64 KiB, so that limit is not exceeded.
    let buf_words = if subtree { 16 * 1024 } else { 1024 };
    let mut buf = vec![0u32; buf_words];
    let buf_len = (buf.len() * std::mem::size_of::<u32>()) as u32;

    // The pending overlapped IO is referenced by the kernel until it completes, so it is kept
    // outside the loop.
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    let handles = [io_event, stop_event];
    // `io_pending`: ReadDirectoryChangesW has been issued and is awaiting completion.
    // `pending_change`: an unnotified change is pending (the debounce window is being measured).
    let mut io_pending = false;
    let mut pending_change = false;
    // For rename pairing of the list differential (events=Some). It holds `RENAMED_OLD_NAME` and
    // combines it with the following `RENAMED_NEW_NAME` (in the same buffer or the next one). If
    // the debounce expires without NEW arriving across the window, it is settled as a deletion
    // (#548).
    let mut pending_old: Option<String> = None;

    loop {
        if !io_pending {
            overlapped = OVERLAPPED {
                hEvent: io_event,
                ..Default::default()
            };
            let issued = unsafe {
                ReadDirectoryChangesW(
                    dir,
                    buf.as_mut_ptr().cast(),
                    buf_len,
                    subtree, // bWatchSubtree
                    NOTIFY_FILTER,
                    None,
                    Some(&mut overlapped),
                    None,
                )
            };
            if issued.is_err() {
                publish_arm_result(&armed, false);
                break;
            }
            io_pending = true;
            // Having got this far, the watch request has been queued in the kernel = arming is
            // complete. Changes that happen from now on are subject to detection, so release the
            // waiting caller (#1155).
            publish_arm_result(&armed, true);
        }

        // While a change is pending, wait for the debounce window, and if no further change comes,
        // settle the notification on TIMEOUT. With nothing pending, wait indefinitely until the
        // next change.
        let timeout = if pending_change {
            debounce_ms
        } else {
            windows::Win32::System::Threading::INFINITE
        };
        let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout) };

        if wait == WAIT_OBJECT_0 {
            // A change notification. It is not notified here but held pending, and notified all at
            // once, once, when the debounce window expires.
            let mut bytes = 0u32;
            let io_ok = unsafe { GetOverlappedResult(dir, &overlapped, &mut bytes, false) };
            // If the watched directory itself is deleted / renamed and the I/O ends abnormally,
            // `GetOverlappedResult` returns an error. Re-issuing here makes
            // `ReadDirectoryChangesW` on the deleted handle complete immediately with an error →
            // io_event is signaled constantly → `WaitForMultipleObjects` returns the io_event with
            // the smallest index every time and stop_event is starved → it falls into a tight loop
            // that accumulates `FsEvent::Overflow` endlessly (the `join()` of Drop also blocks
            // forever, Issue #572). Its own deletion / rename is detected by the parent-directory
            // watch (#552) and the existence-check timer, so this watch may end here.
            if io_ok.is_err() {
                break;
            }
            // Differential update (events=Some): normalize the changes to FsEvent (including rename
            // pairing) and accumulate them in the queue. bytes==0 is an overflow, so put in
            // Overflow and prompt the receiving side to do a full re-enumeration. The list watch
            // (None) does not parse and aggregates into a notification.
            if let Some(ev) = &events {
                if bytes == 0 {
                    pending_old = None;
                    if let Ok(mut g) = ev.lock() {
                        g.push(FsEvent::Overflow);
                    }
                } else {
                    let raw = parse_raw_events(&buf, bytes as usize);
                    let mut out = Vec::new();
                    pair_events(&raw, &mut pending_old, &mut out);
                    if !out.is_empty()
                        && let Ok(mut g) = ev.lock()
                    {
                        g.extend(out);
                    }
                }
            }
            io_pending = false;
            pending_change = true;
        } else if wait == WAIT_TIMEOUT {
            // The debounce window has expired. Notify the UI of the pending change only once.
            // The IO already issued is left as it is (io_pending=true) and keeps waiting for the
            // next change.
            if pending_change {
                // A rename OLD for which NEW did not come within the window is settled as a
                // deletion (rescue across windows, #548).
                if let (Some(ev), Some(old)) = (&events, pending_old.take())
                    && let Ok(mut g) = ev.lock()
                {
                    g.push(FsEvent::Removed(old));
                }
                on_change();
                pending_change = false;
            }
        } else {
            // A stop request (WAIT_OBJECT_0 + 1) or a wait failure. Abort the pending IO and end.
            if io_pending {
                unsafe {
                    let _ = CancelIoEx(dir, Some(&overlapped));
                    let mut bytes = 0u32;
                    // Wait until the cancellation completes before closing the handle (to prevent
                    // the kernel from writing into the buffer).
                    let _ = GetOverlappedResult(dir, &overlapped, &mut bytes, true);
                }
            }
            break;
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
        let _ = CloseHandle(dir);
    }
}

/// Scans the `FILE_NOTIFY_INFORMATION` sequence that `ReadDirectoryChangesW` wrote and returns the
/// raw event sequence of `(Action, name)` (list differential update #548). It is a non-recursive
/// watch, so `FileName` is the base name directly under the watch root. This is the plain event
/// sequence before pairing, and the combining is done by [`pair_events`].
///
/// The records are not trusted: on a network share they are relayed from the server's
/// CHANGE_NOTIFY response (#3224). Every field is read through bounds-checked indexing, `bytes` is
/// capped at the buffer length, and a record whose name does not fit in the written bytes, or a
/// `NextEntryOffset` that is not DWORD-aligned, lands inside the current record or runs past the
/// written bytes, drops the rest of the buffer.
fn parse_raw_events(buf: &[u32], bytes: usize) -> Vec<(FILE_ACTION, String)> {
    /// `NextEntryOffset`, `Action` and `FileNameLength`; `FileName` follows.
    const HEADER: usize = 12;
    // SAFETY: a `u32` slice is valid to view as bytes of four times its length (any bit pattern is
    // a valid `u8`, and `u8` has no alignment requirement).
    let all = unsafe {
        std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), std::mem::size_of_val(buf))
    };
    let data = &all[..bytes.min(all.len())];
    let read_u32 = |at: usize| {
        u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize
    };

    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        let remaining = data.len() - offset;
        if remaining < HEADER {
            break;
        }
        let next = read_u32(offset);
        let action = FILE_ACTION(read_u32(offset + 4) as u32);
        let name_bytes = read_u32(offset + 8);
        if name_bytes > remaining - HEADER {
            break;
        }
        let name_start = offset + HEADER;
        let name: Vec<u16> = data[name_start..name_start + name_bytes]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        // An empty name is kept, not skipped: the receivers' `contain_events` turns it into an
        // overflow (#3284). Skipping it here would lose the change silently — an empty NEW side of
        // a rename would leave only the OLD side, applied as a removal with no re-listing.
        out.push((action, String::from_utf16_lossy(&name)));
        // The next record has to start after this one's name: overlapping records would let a
        // 64 KiB buffer yield thousands of near-full-length names (quadratic work and memory).
        // The length check at the top of the loop stops the walk once it passes the written bytes.
        if next == 0 || next % 4 != 0 || next < HEADER + name_bytes || next > remaining {
            break;
        }
        offset += next;
    }
    out
}

/// If there is a held rename OLD, settles it as a deletion event and clears `pending_old`.
fn flush_pending(pending_old: &mut Option<String>, out: &mut Vec<FsEvent>) {
    if let Some(old) = pending_old.take() {
        out.push(FsEvent::Removed(old));
    }
}

/// Converts the raw event sequence `raw` (`(Action, name)`) into normalized [`FsEvent`]s (rename
/// coherence #548).
///
/// `FILE_ACTION_RENAMED_OLD_NAME` is held in `pending_old` and combined with the following
/// `RENAMED_NEW_NAME` into a single `Renamed`. OLD/NEW can span buffers, so `pending_old` is
/// carried over between calls. If something other than NEW comes right after OLD (it cannot
/// happen, but defensively), the held OLD is settled as a deletion. If NEW comes alone (the
/// preceding OLD is outside the window), it is treated as an addition.
fn pair_events(
    raw: &[(FILE_ACTION, String)],
    pending_old: &mut Option<String>,
    out: &mut Vec<FsEvent>,
) {
    // FILE_ACTION is a newtype and cannot be used in a const pattern, so branch with `==`.
    for (action, name) in raw {
        let a = *action;
        if a == FILE_ACTION_ADDED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Added(name.clone()));
        } else if a == FILE_ACTION_REMOVED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Removed(name.clone()));
        } else if a == FILE_ACTION_MODIFIED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Modified(name.clone()));
        } else if a == FILE_ACTION_RENAMED_OLD_NAME {
            flush_pending(pending_old, out);
            *pending_old = Some(name.clone());
        } else if a == FILE_ACTION_RENAMED_NEW_NAME {
            match pending_old.take() {
                Some(old) => out.push(FsEvent::Renamed {
                    old_name: old,
                    new_name: name.clone(),
                }),
                None => out.push(FsEvent::Added(name.clone())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The debounce window used by the tests that place a real watch. The value itself is not what
    /// is verified, so the same 150ms as the default is used, to run under the same condition as
    /// before #1375.
    const TEST_DEBOUNCE: Duration = Duration::from_millis(150);

    fn raw(action: FILE_ACTION, name: &str) -> (FILE_ACTION, String) {
        (action, name.to_string())
    }

    /// One `FILE_NOTIFY_INFORMATION` record as bytes, with the header fields given explicitly so a
    /// test can lie about them. The name is padded to a DWORD boundary.
    fn record(next: u32, action: FILE_ACTION, name_len_field: u32, name: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&next.to_le_bytes());
        b.extend_from_slice(&action.0.to_le_bytes());
        b.extend_from_slice(&name_len_field.to_le_bytes());
        for u in name.encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b
    }

    /// The bytes as the DWORD-aligned buffer `ReadDirectoryChangesW` writes into, padded with
    /// `0xFF` so a read past the record would show up as a garbage name rather than as zeros.
    fn notify_buffer(bytes: &[u8], words: usize) -> Vec<u32> {
        let mut padded = bytes.to_vec();
        padded.resize(words * 4, 0xFF);
        padded
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect()
    }

    fn name_bytes(name: &str) -> u32 {
        (name.encode_utf16().count() * 2) as u32
    }

    /// A well-formed chain of two records is read in full (#3224 rewrote the walk).
    #[test]
    fn parse_reads_well_formed_chain() {
        let first = record(0, FILE_ACTION_ADDED, name_bytes("a.txt"), "a.txt");
        let first = record(
            first.len() as u32,
            FILE_ACTION_ADDED,
            name_bytes("a.txt"),
            "a.txt",
        );
        let second = record(0, FILE_ACTION_REMOVED, name_bytes("bb"), "bb");
        let bytes = [first, second].concat();
        let buf = notify_buffer(&bytes, 64);
        assert_eq!(
            parse_raw_events(&buf, bytes.len()),
            vec![
                raw(FILE_ACTION_ADDED, "a.txt"),
                raw(FILE_ACTION_REMOVED, "bb")
            ]
        );
    }

    /// A record with an empty name is passed on rather than skipped, so the receivers refuse it
    /// as an overflow instead of losing the change (#3284 review). With the skip, the empty NEW
    /// side of a rename vanished and the OLD side was applied alone as a removal.
    #[test]
    fn parse_keeps_empty_names_so_they_become_an_overflow() {
        let old = record(
            0,
            FILE_ACTION_RENAMED_OLD_NAME,
            name_bytes("a.txt"),
            "a.txt",
        );
        let old = record(
            old.len() as u32,
            FILE_ACTION_RENAMED_OLD_NAME,
            name_bytes("a.txt"),
            "a.txt",
        );
        let new = record(0, FILE_ACTION_RENAMED_NEW_NAME, 0, "");
        let bytes = [old, new].concat();
        let buf = notify_buffer(&bytes, 64);

        let raw_events = parse_raw_events(&buf, bytes.len());
        assert_eq!(
            raw_events,
            vec![
                raw(FILE_ACTION_RENAMED_OLD_NAME, "a.txt"),
                raw(FILE_ACTION_RENAMED_NEW_NAME, "")
            ]
        );
        let mut pending_old = None;
        let mut out = Vec::new();
        pair_events(&raw_events, &mut pending_old, &mut out);
        assert_eq!(pending_old, None, "the empty NEW side completes the pair");
        assert_eq!(
            crate::domain::watcher::contain_events(out, false),
            vec![FsEvent::Overflow]
        );
    }

    /// A `FileNameLength` that runs past the written bytes drops the record instead of reading the
    /// bytes that follow it (#3224).
    #[test]
    fn parse_drops_record_whose_name_overruns_bytes() {
        let first = record(0, FILE_ACTION_ADDED, name_bytes("ok"), "ok");
        let first = record(
            first.len() as u32,
            FILE_ACTION_ADDED,
            name_bytes("ok"),
            "ok",
        );
        let liar = record(0, FILE_ACTION_ADDED, 200, "x");
        let bytes = [first, liar].concat();
        let buf = notify_buffer(&bytes, 256);
        assert_eq!(
            parse_raw_events(&buf, bytes.len()),
            vec![raw(FILE_ACTION_ADDED, "ok")]
        );
        // Even a length far beyond the buffer itself is rejected.
        let huge = record(0, FILE_ACTION_ADDED, u32::MAX, "x");
        let buf = notify_buffer(&huge, 4);
        assert!(parse_raw_events(&buf, huge.len()).is_empty());
    }

    /// A record whose header is cut off by `bytes` is dropped, keeping the records before it.
    #[test]
    fn parse_drops_truncated_header() {
        let first = record(0, FILE_ACTION_ADDED, name_bytes("ok"), "ok");
        let first = record(
            first.len() as u32,
            FILE_ACTION_ADDED,
            name_bytes("ok"),
            "ok",
        );
        let second = record(0, FILE_ACTION_ADDED, name_bytes("lost"), "lost");
        let bytes = [first.clone(), second].concat();
        let buf = notify_buffer(&bytes, 64);
        assert_eq!(
            parse_raw_events(&buf, first.len() + 8),
            vec![raw(FILE_ACTION_ADDED, "ok")]
        );
    }

    /// A `NextEntryOffset` that is not DWORD-aligned ends the walk (#3224).
    #[test]
    fn parse_stops_on_misaligned_next_offset() {
        let first = record(0, FILE_ACTION_ADDED, name_bytes("ok"), "ok");
        let first = record(
            first.len() as u32 + 2,
            FILE_ACTION_ADDED,
            name_bytes("ok"),
            "ok",
        );
        let second = record(0, FILE_ACTION_ADDED, name_bytes("lost"), "lost");
        let bytes = [first, vec![0, 0], second, vec![0, 0]].concat();
        let buf = notify_buffer(&bytes, 64);
        assert_eq!(
            parse_raw_events(&buf, bytes.len()),
            vec![raw(FILE_ACTION_ADDED, "ok")]
        );
    }

    /// A `NextEntryOffset` that lands inside the current record's name ends the walk, so
    /// overlapping records cannot multiply the work over one buffer (#3224).
    #[test]
    fn parse_stops_on_overlapping_next_offset() {
        // Every DWORD is 4, so the record at any 4-byte offset reads as `NextEntryOffset = 4`,
        // `Action = 4`, `FileNameLength = 4` with a non-empty name: without the overlap check the
        // walk yields one event per DWORD.
        let buf = vec![4u32; 64];
        let events = parse_raw_events(&buf, 64 * 4);
        assert_eq!(events.len(), 1, "{events:?}");

        // Past the fixed header but still inside the name: the first record's 16-byte name
        // carries a well-formed record at offset 16, which must not be read as a second event.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16u32.to_le_bytes()); // NextEntryOffset: inside the name
        bytes.extend_from_slice(&FILE_ACTION_ADDED.0.to_le_bytes());
        bytes.extend_from_slice(&16u32.to_le_bytes()); // FileNameLength: bytes 12..28
        bytes.extend_from_slice(&[b'a', 0, b'b', 0]);
        bytes.extend_from_slice(&0u32.to_le_bytes()); // hidden record: NextEntryOffset = 0
        bytes.extend_from_slice(&FILE_ACTION_ADDED.0.to_le_bytes());
        bytes.extend_from_slice(&name_bytes("xy").to_le_bytes());
        bytes.extend_from_slice(&[b'x', 0, b'y', 0]);
        let buf = notify_buffer(&bytes, 16);
        let events = parse_raw_events(&buf, bytes.len());
        assert_eq!(events.len(), 1, "{events:?}");
        assert_ne!(events[0].1, "xy");
    }

    /// A `NextEntryOffset` that jumps past the written bytes ends the walk, and a `bytes` larger
    /// than the buffer is capped at the buffer instead of being trusted.
    #[test]
    fn parse_clamps_bytes_and_offsets_to_buffer() {
        let jump = record(4096, FILE_ACTION_ADDED, name_bytes("ok"), "ok");
        let buf = notify_buffer(&jump, 8);
        assert_eq!(
            parse_raw_events(&buf, jump.len()),
            vec![raw(FILE_ACTION_ADDED, "ok")]
        );
        assert_eq!(
            parse_raw_events(&buf, usize::MAX),
            vec![raw(FILE_ACTION_ADDED, "ok")]
        );
        // A name that fits the claimed `bytes` but not the buffer is dropped.
        let long = record(0, FILE_ACTION_ADDED, 64, "x");
        let buf = notify_buffer(&long, 4);
        assert!(parse_raw_events(&buf, usize::MAX).is_empty());
    }

    /// The millisecond conversion of the debounce window does not turn into `INFINITE` (#1375).
    ///
    /// For the timeout of `WaitForMultipleObjects`, `u32::MAX` is `INFINITE` itself, and if a
    /// window that is too large saturates to this value, **a pending change is never notified**
    /// (it waits until the next change comes). The settings side clamps at 10 seconds, but the
    /// conversion side is also pinned to stop short of the upper limit.
    #[test]
    fn debounce_timeout_never_becomes_infinite() {
        assert_eq!(debounce_timeout_ms(Duration::from_millis(150)), 150);
        assert_eq!(debounce_timeout_ms(Duration::ZERO), 0);
        assert_eq!(
            debounce_timeout_ms(Duration::MAX),
            u32::MAX - 1,
            "if it saturated to INFINITE (u32::MAX), a pending change would never be notified"
        );
        assert_ne!(
            debounce_timeout_ms(Duration::MAX),
            windows::Win32::System::Threading::INFINITE
        );
    }

    #[test]
    fn pairs_adjacent_old_and_new_into_single_rename() {
        let input = vec![
            raw(FILE_ACTION_RENAMED_OLD_NAME, "old.txt"),
            raw(FILE_ACTION_RENAMED_NEW_NAME, "new.txt"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![FsEvent::Renamed {
                old_name: "old.txt".into(),
                new_name: "new.txt".into(),
            }]
        );
        assert!(pending.is_none());
    }

    #[test]
    fn pairs_old_and_new_across_buffers() {
        // Even if OLD is at the end of one buffer and NEW at the start of the next, they combine
        // into one.
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(
            &[raw(FILE_ACTION_RENAMED_OLD_NAME, "a")],
            &mut pending,
            &mut out,
        );
        assert!(out.is_empty());
        assert_eq!(pending, Some("a".to_string()));
        pair_events(
            &[raw(FILE_ACTION_RENAMED_NEW_NAME, "b")],
            &mut pending,
            &mut out,
        );
        assert_eq!(
            out,
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }]
        );
        assert!(pending.is_none());
    }

    #[test]
    fn lone_new_name_becomes_added() {
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(
            &[raw(FILE_ACTION_RENAMED_NEW_NAME, "moved-in.txt")],
            &mut pending,
            &mut out,
        );
        assert_eq!(out, vec![FsEvent::Added("moved-in.txt".into())]);
    }

    #[test]
    fn translates_basic_actions() {
        let input = vec![
            raw(FILE_ACTION_ADDED, "a"),
            raw(FILE_ACTION_MODIFIED, "b"),
            raw(FILE_ACTION_REMOVED, "c"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![
                FsEvent::Added("a".into()),
                FsEvent::Modified("b".into()),
                FsEvent::Removed("c".into()),
            ]
        );
    }

    #[test]
    fn pending_old_followed_by_unrelated_action_flushes_as_removed() {
        // If an action other than NEW comes right after OLD, the held OLD is settled as a deletion.
        let input = vec![
            raw(FILE_ACTION_RENAMED_OLD_NAME, "x"),
            raw(FILE_ACTION_ADDED, "y"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![FsEvent::Removed("x".into()), FsEvent::Added("y".into())]
        );
        assert!(pending.is_none());
    }

    /// Smoke test related to Issue #572: confirms that even if the watched directory itself is
    /// deleted, `watch_loop` does not run away (endlessly accumulating `FsEvent::Overflow`) and
    /// the worker thread ends in a short time.
    ///
    /// `Drop` leaves the join to the worker reaper thread and returns at once (#1214), so the
    /// completion of Drop cannot detect a runaway. The end of the worker itself is observed by
    /// "the clone of `events` that the worker holds is released and `strong_count` returns to 1".
    ///
    /// Note: the essential runaway of #572 occurs when `ReadDirectoryChangesW` on the deleted
    /// handle keeps completing immediately with an **error** (the route where
    /// `GetOverlappedResult` returns an error). This error completion occurs in a real environment
    /// when sending to the Recycle Bin (DELETE_PENDING), but may not reproduce with a hard
    /// deletion by `remove_dir_all`, so this test alone does not necessarily catch a regression.
    /// Verification of the OS-dependent runaway itself is secured by reproducing it on a real
    /// machine. Here only the basic invariant "teardown does not break down after the watched
    /// target is deleted" is guarded.
    #[test]
    fn drop_completes_promptly_when_watched_dir_deleted() {
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watched");
        std::fs::create_dir(&watched).unwrap();
        std::fs::write(watched.join("a.txt"), b"x").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            &watched,
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            false,
        )
        .expect("watcher creation");

        // Wait until the worker finishes issuing ReadDirectoryChangesW (arming is complete). With a
        // fixed sleep, under high load the deletion would happen before the issue, and the test
        // would go green without the verification condition "the pending I/O completes with an
        // error" holding (missing a regression of #572), so wait at the observation point to
        // guarantee that it holds (#1155).
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "watcher did not arm: the deletion below would not exercise a pending I/O"
        );

        // Hard-delete the watched target itself (there is a handle with FILE_SHARE_DELETE, so it
        // becomes DELETE_PENDING and the pending I/O completes with an error).
        std::fs::remove_dir_all(&watched).unwrap();

        // Drop returns at once. If it runs away, watch_loop keeps running and the clone of events
        // is not released, which is detected by strong_count not dropping until the timeout.
        drop(watcher);
        crate::tests::wait::until(
            || Arc::strong_count(&events) == 1,
            "watch_loop ending (if it does not arrive, it keeps running over the deleted directory)",
        );

        // If it runs away, Overflow is piled up endlessly. If healthy, a few at most.
        let count = events.lock().unwrap().len();
        assert!(count < 1000, "watch_loop accumulated {count} events (spin)");
    }

    /// The opening of the watch handle is **not done on the calling thread** (#1214).
    ///
    /// Pass a path that does not exist. With a synchronous implementation `CreateFileW` would fail
    /// on the spot and `new()` would return `Err`, so returning `Ok` is itself the detection that
    /// the open has left the calling thread (a #1192/#1198-style test that can detect the
    /// asynchrony even on a fast local FS). The open failure shows up as an arming failure, and
    /// `false` is settled without waiting for the timeout to expire.
    #[test]
    fn new_does_not_open_handle_on_caller_thread() {
        use std::time::Duration;

        // Create a tempdir and delete it at once, to get a path that "certainly does not exist".
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        drop(dir);

        let watcher = DirectoryWatcher::new(&missing, Box::new(|| {}), None, TEST_DEBOUNCE, false)
            .expect("new() must not touch the filesystem on the caller thread");
        assert!(
            !watcher.wait_until_armed(Duration::from_secs(10)),
            "arming must fail for a missing path"
        );
    }

    /// A watch whose open failed is **recovered by itself** as the worker retries (#1214,
    /// PR#1218 P2).
    ///
    /// With the open made asynchronous, a failure cannot be observed from the caller (`Err` is not
    /// returned), and because of the caller's "do not re-attach for the same path" guard it is not
    /// retried by a refresh either. This retry is the substitute for the recovery route of the
    /// synchronous-open era — `Err` → fallback to no watch → retry on every refresh — and the test
    /// checks that if a target that could not be opened for a while appears later, the watch
    /// starts.
    #[test]
    fn worker_retries_open_until_directory_appears() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let watched = root.path().join("late");

        let notified = Arc::new(AtomicBool::new(false));
        let notified_cb = notified.clone();
        let watcher = DirectoryWatcher::new(
            &watched,
            Box::new(move || notified_cb.store(true, Ordering::SeqCst)),
            None,
            TEST_DEBOUNCE,
            false,
        )
        .expect("watcher creation");
        // A failure of the first attempt is settled as an arming failure (this observation point is
        // not overturned even if recovery follows).
        assert!(
            !watcher.wait_until_armed(Duration::from_secs(10)),
            "arming must fail while the directory does not exist"
        );

        // The watched target appears. On a later retry the handle opens and the watch starts.
        std::fs::create_dir(&watched).unwrap();

        // The exact moment of starting cannot be observed (armed is already settled as false), so
        // keep making changes and poll for the notification. With a single creation it would fall
        // "before the watch is placed" and be missed, giving a false red even if the retry works.
        let started = Instant::now();
        let mut i = 0;
        while !notified.load(Ordering::SeqCst)
            && started.elapsed() < crate::tests::wait::ASYNC_RESULT_TIMEOUT
        {
            let _ = std::fs::write(watched.join(format!("f{i}.txt")), b"x");
            i += 1;
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(
            notified.load(Ordering::SeqCst),
            "watcher did not recover after the watched directory appeared"
        );
    }

    /// A recursive watch (`subtree=true`) also detects changes **inside subfolders** under the
    /// watch root, and the name that [`FsEvent`] carries becomes a path relative to the watch root
    /// (`\`-separated) (#2250 M1). A non-recursive watch would not receive this change — that is
    /// what this test guards.
    #[test]
    fn subtree_watch_reports_paths_relative_to_the_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("a")).unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            root.path(),
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            true,
        )
        .expect("watcher creation");
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "subtree watcher did not arm"
        );

        std::fs::write(root.path().join("a").join("b.txt"), b"x").unwrap();

        crate::tests::wait::until(
            || {
                events
                    .lock()
                    .unwrap()
                    .contains(&FsEvent::Added("a\\b.txt".to_string()))
            },
            "FsEvent::Added(\"a\\\\b.txt\") from the subtree watch",
        );
    }

    /// Pins the actual behavior when a rename between subfolders (a move within the same volume)
    /// arrives in a recursive watch (#2250 M1). **Measured**: a move between subfolders by
    /// `std::fs::rename` (`a\x.txt` → `c\x.txt`, within the same volume) arrives not as a
    /// `RENAMED_OLD_NAME`/`RENAMED_NEW_NAME` pair but as two entries, `FILE_ACTION_REMOVED` (on the
    /// old parent `a` side) + `FILE_ACTION_ADDED` (on the new parent `c` side)
    /// (`FILE_ACTION_RENAMED_*` covers only a rename within the same directory, and a move that
    /// changes the parent does not ride on this notification family). So it becomes
    /// `FsEvent::Removed("a\\x.txt")` + `FsEvent::Added("c\\x.txt")` — this is a different route
    /// from a non-recursive rename within a single directory, so no change is needed on the
    /// `pair_events` side (the names pass through as they are, as paths relative to the watch
    /// root).
    #[test]
    fn subtree_watch_reports_cross_subfolder_move_as_remove_and_add() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("a")).unwrap();
        std::fs::create_dir(root.path().join("c")).unwrap();
        std::fs::write(root.path().join("a").join("x.txt"), b"x").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            root.path(),
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            true,
        )
        .expect("watcher creation");
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "subtree watcher did not arm"
        );

        std::fs::rename(
            root.path().join("a").join("x.txt"),
            root.path().join("c").join("x.txt"),
        )
        .unwrap();

        crate::tests::wait::until(
            || {
                let g = events.lock().unwrap();
                g.contains(&FsEvent::Removed("a\\x.txt".to_string()))
                    && g.contains(&FsEvent::Added("c\\x.txt".to_string()))
            },
            "Removed(\"a\\\\x.txt\") + Added(\"c\\\\x.txt\") from the subtree watch",
        );
    }
}
