//! Hosts IPreviewHandler outside the UI thread (#1363).
//!
//! The hosting of #849 did everything from creation through `DoPreview`, `SetRect` and `Unload`
//! as synchronous COM calls on the UI thread. Nearly all handlers run in prevhost.exe (a
//! surrogate) or a LocalServer, so **a crash is already quarantined**, but **a freeze was not
//! quarantined** — while the surrogate does not respond, the UI thread stays in the STA's modal
//! loop. This loop answers sent messages (`WM_NULL` is answered immediately, and the OS does not
//! judge the window "not responding" either), but it **does not deliver key or mouse input**, so
//! from the user's point of view it is frozen (measured by suspending prevhost: a posted `↓` was
//! not processed for 15 seconds or more, and was processed right after resuming).
//!
//! So all COM calls are made on **one dedicated STA thread per display**, and the UI thread only
//! posts commands and does not wait.
//!
//! - The completion of creation reaches the host as [`NFPV_HANDLER_DONE`]. [`SessionTable`] holds
//!   the deadline until it arrives, and once it passes the host switches to the fallback and
//!   **abandons** that thread (because it cannot be stopped).
//! - The handler (CLSID) of an abandoned thread is **quarantined** until that thread comes back.
//!   The same surrogate would hang again on the next creation, so it falls to the fallback without
//!   waiting, and dangling threads are not piled up. When it comes back (when a late completion
//!   arrives), the quarantine is lifted.
//! - Threads are separated per display. Even if `Unload` hangs, the next display does not wait for
//!   it.
//! - However, **creations of the same handler (CLSID) are lined up only up to
//!   [`MAX_LOADING_PER_CLSID`]** (#2482). A request over the limit is held back in a single slot
//!   without starting a thread (a request that comes later overwrites it), and is started when the
//!   earlier one returns. The quarantine does not act until the first deadline, so without a limit,
//!   while selections kept being sent to a hung surrogate dozens of creations lined up, and even
//!   after it came back the next display was delayed by 10 seconds or more waiting for them to be
//!   processed (measured).
//!
//! The holder (the child window that contains the handler window) is **created and owned by the
//! worker**. The worker destroys it itself, and the UI side applies only asynchronous window
//! operations (`ShowWindowAsync` / `SWP_ASYNCWINDOWPOS`). A synchronous window operation stops the
//! UI thread together with the other thread if that thread is stopped.
//!
//! **What cannot be quarantined**: an in-proc handler without a surrogate runs inside this worker,
//! so a crash takes down the whole process. If that handler stalls in its own code (does not pump
//! messages), it is tied to the UI's window through the holder, so destroying the host (closing
//! the window) is made to wait. The holder is created **after** the initialization (synchronous
//! file I/O) so that it is not tied up while that stalls on a NAS. If only an out-of-proc handler
//! stalls, the worker pumps sent messages while waiting in COM, so the UI is not made to wait.

use crate::domain::error::ErrorDetail;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, SW_HIDE, SW_SHOWNA, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPos, ShowWindowAsync, TranslateMessage, WM_APP, WM_USER,
};

/// The worker finished creation (success or failure is in [`HandlerSession::outcome`]). The
/// [`SessionId`] is in `wparam`.
pub const NFPV_HANDLER_DONE: u32 = WM_USER + 0x129;

/// The ID of the timer that watches the deadlines (`SetTimer` on the host window).
pub const HANDLER_WATCH_TIMER: usize = 0x1363;

/// The watch interval. The judgment of a deadline is delayed by this granularity.
pub const HANDLER_WATCH_INTERVAL_MS: u32 = 500;

/// The upper limit for waiting for creation (from `CoCreateInstance` to `DoPreview`).
///
/// Office-type handlers start things like `WINWORD.EXE -Embedding` the first time, so several
/// seconds is normal. The value is sufficiently longer than that, yet short enough to cut off
/// before it feels "frozen".
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(15);

/// The upper limit of creations run at the same time for the same handler (CLSID) (#2482).
///
/// It is 1. Within the same surrogate creation proceeds almost only serially, so lining them up
/// does not make it faster, and only increases the number abandoned when it hangs.
pub const MAX_LOADING_PER_CLSID: usize = 1;

/// A thread message that only wakes the worker. The content is carried by a channel.
const WM_WAKE: u32 = WM_APP + 0x363;

pub type SessionId = u64;

// ─── The table of deadlines and quarantine (pure logic) ──────────────────────────────

/// The answer when trying to start a display.
#[derive(Debug, PartialEq, Eq)]
pub enum Begin {
    /// Creation may start with this handler.
    Start(SessionId),
    /// This handler did not respond last time and has not come back yet. Fall to the fallback
    /// without waiting.
    Quarantined,
    /// Creations of the same handler are running up to the limit. Hold it back without starting a
    /// thread (when the earlier one settles, [`SessionTable::poll_pending`] gives the answer).
    Deferred,
}

/// Where a held-back request goes ([`SessionTable::poll_pending`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Pending {
    /// There is no held-back request.
    Idle,
    /// The earlier one is still running. Keep waiting.
    Waiting,
    /// A slot opened, so it may start.
    Start(SessionId),
    /// The earlier one passed its deadline and the handler was quarantined. Fall to the fallback
    /// without waiting.
    Quarantined,
}

/// What the UI does when a completion arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoneAction {
    /// The session that should be shown now succeeded. Show the holder.
    Show,
    /// The session that should be shown now failed. Fall to the fallback used at creation.
    Fallback,
    /// A session that is no longer shown (already replaced or abandoned). Do nothing (the
    /// destruction is done by the worker with the `Unload` it has already received).
    Discard,
}

/// Holds the deadlines of sessions being created and the quarantine of handlers that did not
/// respond. Only the UI thread touches it.
#[derive(Debug, Default)]
pub struct SessionTable {
    next_id: SessionId,
    /// The session that should be shown in the pane now.
    current: Option<SessionId>,
    /// Sessions whose completion has not arrived yet → (CLSID, deadline). Replaced ones are also
    /// tracked until their deadline (if the replaced side is hung, the next creation for the same
    /// surrogate will hang too).
    loading: HashMap<SessionId, (u128, Instant)>,
    /// Sessions abandoned after passing their deadline → CLSID. That CLSID is quarantined until
    /// the completion arrives.
    hung: HashMap<SessionId, u128>,
    /// The CLSID of the request that should be shown in the pane now and is held back because it
    /// hit the limit (#2482). It is never set at the same time as `current` (both mean "what
    /// should be shown now").
    pending: Option<u128>,
}

impl SessionTable {
    /// Starts a new display with `clsid`. If it is quarantined it does not start, and if creations
    /// of the same handler are running up to the limit it is held back. Either way, the previous
    /// session (and the previous held-back request) is no longer shown.
    pub fn begin(&mut self, clsid: u128, now: Instant) -> Begin {
        self.current = None;
        let begin = self.try_start(clsid, now);
        self.pending = (begin == Begin::Deferred).then_some(clsid);
        begin
    }

    /// Checks whether the held-back request can proceed. Call it after the earlier one has settled
    /// ([`Self::on_done`] / [`Self::on_tick`]). When it returns `Start` / `Quarantined`, the
    /// held-back request is gone.
    pub fn poll_pending(&mut self, now: Instant) -> Pending {
        let Some(clsid) = self.pending else {
            return Pending::Idle;
        };
        let begin = self.try_start(clsid, now);
        if begin != Begin::Deferred {
            self.pending = None;
        }
        match begin {
            Begin::Start(id) => Pending::Start(id),
            Begin::Quarantined => Pending::Quarantined,
            Begin::Deferred => Pending::Waiting,
        }
    }

    /// Checks the quarantine and the limit, and if it can start, puts it into the table and makes
    /// it the session to be shown now.
    fn try_start(&mut self, clsid: u128, now: Instant) -> Begin {
        if self.is_quarantined(clsid) {
            return Begin::Quarantined;
        }
        let running = self.loading.values().filter(|(c, _)| *c == clsid).count();
        if running >= MAX_LOADING_PER_CLSID {
            return Begin::Deferred;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.loading.insert(id, (clsid, now + HANDLER_TIMEOUT));
        self.current = Some(id);
        Begin::Start(id)
    }

    /// Lets go of the session being shown (or about to be shown) and the held-back request. For
    /// replacing the content and destroying the pane.
    pub fn release_current(&mut self) {
        self.current = None;
        self.pending = None;
    }

    /// Treats a started session as if it never happened, because the worker could not be started.
    /// If it were left in the table of deadlines, the completion would never arrive, the deadline
    /// would pass, and that CLSID would be quarantined permanently.
    pub fn abandon(&mut self, id: SessionId) {
        self.loading.remove(&id);
        if self.current == Some(id) {
            self.current = None;
        }
    }

    /// A completion arrived.
    pub fn on_done(&mut self, id: SessionId, ok: bool) -> DoneAction {
        // An abandoned one came back = that surrogate is running. **Lift the quarantine of that
        // CLSID entirely** — before the limit (#2482), the sessions abandoned while sending kept
        // going fast numbered in the dozens, and waiting for all of them to come back left a
        // running handler uncalled for a long time (on a real machine: 10 were still left 25
        // seconds after resuming). With the limit at 1 the same CLSID is no longer lined up twice,
        // but even if the limit is raised we do not wait for all of them.
        // The rest that come back later are not in the table, so they become `Discard` below.
        if let Some(clsid) = self.hung.remove(&id) {
            self.hung.retain(|_, c| *c != clsid);
            return DoneAction::Discard;
        }
        self.loading.remove(&id);
        if self.current != Some(id) {
            return DoneAction::Discard;
        }
        if ok {
            DoneAction::Show
        } else {
            self.current = None;
            DoneAction::Fallback
        }
    }

    /// Abandons sessions past their deadline. **If the session that should be shown now is
    /// included**, its ID is returned (the UI switches to the fallback).
    pub fn on_tick(&mut self, now: Instant) -> Option<SessionId> {
        let expired: Vec<SessionId> = self
            .loading
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        let mut current_expired = None;
        for id in expired {
            if let Some((clsid, _)) = self.loading.remove(&id) {
                self.hung.insert(id, clsid);
            }
            if self.current == Some(id) {
                self.current = None;
                current_expired = Some(id);
            }
        }
        current_expired
    }

    /// Whether the deadlines need watching (whether to keep the timer set).
    pub fn is_watching(&self) -> bool {
        !self.loading.is_empty()
    }

    pub fn is_quarantined(&self, clsid: u128) -> bool {
        self.hung.values().any(|c| *c == clsid)
    }

    pub fn current(&self) -> Option<SessionId> {
        self.current
    }
}

// ─── The worker ────────────────────────────────────────────────────────────────

/// Operations on the handler that is alive inside the worker. They are created and called **only
/// on the worker thread** (the STA binding of COM).
pub trait HostedOps {
    fn set_rect(&self, rc: RECT);
    fn set_focus(&self);
    /// `Unload`s and destroys the holder.
    fn unload(self: Box<Self>);
}

/// Creates the handler inside the worker. The holder that was made is written to `holder` (at the
/// moment it is made) — so that the UI can hide it even if creation hangs.
pub trait HandlerLoader: Send + 'static {
    fn load(self: Box<Self>, holder: &AtomicIsize) -> Option<Box<dyn HostedOps>>;
}

/// Success or failure of creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Ok,
    Failed,
}

enum Command {
    SetRect(RECT),
    SetFocus,
    Unload,
}

/// The handle to the worker for one display, held by the UI side. It does not wait even when
/// dropped ([`Self::dispose`]).
pub struct HandlerSession {
    id: SessionId,
    tx: Sender<Command>,
    thread_id: u32,
    holder: Arc<AtomicIsize>,
    outcome: Arc<Mutex<Outcome>>,
    disposed: bool,
}

impl HandlerSession {
    /// Wakes the worker and starts creation. **It returns without waiting for creation.** When it
    /// finishes, `notify` is called (from the worker thread).
    ///
    /// `keep_alive` is something to keep alive while the handler holds the file (the temporary
    /// directory of a virtual file). It is dropped together when the worker ends.
    pub fn start<K: Send + 'static>(
        id: SessionId,
        loader: Box<dyn HandlerLoader>,
        keep_alive: K,
        notify: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Command>();
        let holder = Arc::new(AtomicIsize::new(0));
        let outcome = Arc::new(Mutex::new(Outcome::Pending));
        // Only the thread ID is waited for here (the signal that the message queue has been
        // created; COM is not called yet, so it returns instantly). A `PostThreadMessageW` while
        // there is no queue fails silently.
        let (tid_tx, tid_rx) = channel::<u32>();
        let w_holder = holder.clone();
        let w_outcome = outcome.clone();
        std::thread::Builder::new()
            .name(format!("preview-handler-{id}"))
            .spawn(move || {
                worker_main(loader, rx, tid_tx, &w_holder, &w_outcome, notify);
                drop(keep_alive);
            })?;
        let thread_id = tid_rx.recv().map_err(|_| {
            ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "preview handler worker exited before start",
            )
            .into_io(std::io::ErrorKind::Other)
        })?;
        Ok(Self {
            id,
            tx,
            thread_id,
            holder,
            outcome,
            disposed: false,
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn outcome(&self) -> Outcome {
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The holder the worker made (`None` if not yet).
    pub fn holder(&self) -> Option<HWND> {
        let raw = self.holder.load(Ordering::Acquire);
        (raw != 0).then_some(HWND(raw as *mut _))
    }

    /// Moves the holder to `rc` (in the host's client coordinates) and tells the handler the new
    /// rectangle. Neither waits.
    pub fn set_bounds(&self, rc: RECT) {
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if let Some(holder) = self.holder() {
            // SAFETY: the holder is a window owned by the worker. An asynchronous position change
            // does not wait for the other side.
            unsafe {
                let _ = SetWindowPos(
                    holder,
                    None,
                    rc.left,
                    rc.top,
                    w,
                    h,
                    SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.send(Command::SetRect(RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }));
    }

    /// Shows the holder (does not wait).
    pub fn show(&self) {
        if let Some(holder) = self.holder() {
            // SAFETY: an asynchronous visibility change.
            unsafe {
                let _ = ShowWindowAsync(holder, SW_SHOWNA);
            }
        }
    }

    pub fn set_focus(&self) {
        self.send(Command::SetFocus);
    }

    /// Stops the display. Hides the holder and posts `Unload` to the worker. **It does not wait
    /// even if the worker is hung** — if it is hung, it picks up the `Unload` and cleans up when it
    /// comes back.
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        if let Some(holder) = self.holder() {
            // SAFETY: an asynchronous visibility change.
            unsafe {
                let _ = ShowWindowAsync(holder, SW_HIDE);
            }
        }
        self.send(Command::Unload);
    }

    fn send(&self, cmd: Command) {
        if self.tx.send(cmd).is_ok() {
            // SAFETY: it only wakes the worker. Even if one is missed, the worker re-reads the
            // channel after each command.
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for HandlerSession {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// The real `notify`: posts [`NFPV_HANDLER_DONE`] to the host window.
pub fn post_done_to(host: HWND, id: SessionId) -> Box<dyn FnOnce() + Send> {
    let host = host.0 as isize;
    Box::new(move || {
        // SAFETY: it only posts. If the host is already gone it fails and is discarded.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(host as *mut _)),
                NFPV_HANDLER_DONE,
                WPARAM(id as usize),
                LPARAM(0),
            );
        }
    })
}

/// The worker's OLE initialization (RAII). It uses `OleInitialize`, the same as the UI thread — an
/// in-proc handler creates windows on this thread and may use `RegisterDragDrop` and the OLE
/// clipboard. With `CoInitializeEx` alone, those fail silently with `CO_E_NOTINITIALIZED`.
struct OleScope {
    initialized: bool,
}

impl OleScope {
    fn new() -> Self {
        // SAFETY: it only initializes this thread as STA + OLE.
        let initialized = unsafe { windows::Win32::System::Ole::OleInitialize(None) }.is_ok();
        Self { initialized }
    }
}

impl Drop for OleScope {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: paired with the initialization that succeeded in `new`.
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        }
    }
}

fn worker_main(
    loader: Box<dyn HandlerLoader>,
    rx: Receiver<Command>,
    tid_tx: Sender<u32>,
    holder: &AtomicIsize,
    outcome: &Mutex<Outcome>,
    notify: Box<dyn FnOnce() + Send>,
) {
    let _ole = OleScope::new();
    // SAFETY: it only creates this thread's message queue.
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = tid_tx.send(windows::Win32::System::Threading::GetCurrentThreadId());
    }
    // Always deliver the completion even if the loader panics. If it does not arrive, that CLSID
    // is quarantined permanently once the deadline passes (it cannot be lifted because there is no
    // prospect of it coming back).
    let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loader.load(holder)))
        .ok()
        .flatten();
    if loaded.is_none() {
        // The worker has already destroyed the holder. Clear it so that the UI does not throw
        // window operations at that stale value.
        holder.store(0, Ordering::Release);
    }
    *outcome.lock().unwrap_or_else(|e| e.into_inner()) = if loaded.is_some() {
        Outcome::Ok
    } else {
        Outcome::Failed
    };
    notify();
    let Some(ops) = loaded else {
        return;
    };
    let mut ops = Some(ops);
    loop {
        // Handle all commands first. Even if the modal loop during a COM call eats the waking
        // message, it is re-read here, so nothing is missed.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::SetRect(rc) => {
                    if let Some(o) = ops.as_ref() {
                        o.set_rect(rc);
                    }
                }
                Command::SetFocus => {
                    if let Some(o) = ops.as_ref() {
                        o.set_focus();
                    }
                }
                Command::Unload => {
                    if let Some(o) = ops.take() {
                        o.unload();
                    }
                    holder.store(0, Ordering::Release);
                    return;
                }
            }
        }
        // SAFETY: dispatches messages to this thread's windows (the holder and the in-proc
        // handler's windows).
        unsafe {
            let mut msg = MSG::default();
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == 0 || r.0 == -1 {
                // WM_QUIT / error. The cleanup after the handle has been dropped is left to drop.
                if let Some(o) = ops.take() {
                    o.unload();
                }
                return;
            }
            if msg.hwnd.0.is_null() && msg.message == WM_WAKE {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ─── The real loader (COM) ───────────────────────────────────────────────────

/// Creates a handler from a CLSID and runs `DoPreview` inside a holder made as a child of `host`.
pub struct ComLoader {
    /// The host window (carried as a number because `HWND` is not `Send`).
    pub host: isize,
    pub clsid: u128,
    pub file_path: PathBuf,
    /// The initial rectangle of the holder (in the host's client coordinates).
    pub rect: RECT,
}

impl HandlerLoader for ComLoader {
    fn load(self: Box<Self>, holder_out: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
        // SAFETY: this worker has already initialized the STA with `ComScope`.
        unsafe {
            com::create_hosted_handler(
                self.host,
                self.clsid,
                &self.file_path,
                self.rect,
                holder_out,
            )
        }
        .map(|h| Box::new(h) as Box<dyn HostedOps>)
        .inspect_err(|e| {
            log::debug!(
                "preview: handler create failed clsid={:032x} err={e:?}",
                self.clsid
            );
        })
        .ok()
    }
}

mod com {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::UI::Shell::IPreviewHandler;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetClientRect, WS_CHILD, WS_CLIPCHILDREN,
    };
    use windows::core::{PCWSTR, w};

    /// The handler alive inside the worker, and the holder that contains it.
    pub struct ComHosted {
        handler: IPreviewHandler,
        holder: HWND,
    }

    impl HostedOps for ComHosted {
        fn set_rect(&self, rc: RECT) {
            // SAFETY: called from the worker thread that created the handler.
            unsafe {
                let _ = self.handler.SetRect(&rc);
            }
        }

        fn set_focus(&self) {
            // SAFETY: same as above.
            unsafe {
                let _ = self.handler.SetFocus();
            }
        }

        fn unload(self: Box<Self>) {
            // First prompt the handler to Unload, then destroy the holder (#849). The holder is a
            // window of this thread so it can be destroyed with DestroyWindow, and the handler
            // window under it (including a window of another process) is cleaned up together. With
            // Unload/Release alone, an orphaned preview window remains in the pane.
            // SAFETY: called from the worker thread that created the handler and the holder.
            unsafe {
                let _ = self.handler.Unload();
                let _ = DestroyWindow(self.holder);
            }
        }
    }

    /// Creates a preview handler from a CLSID and runs `DoPreview` inside a holder made as a child
    /// of `host` (#849).
    ///
    /// The handler is hosted inside a dedicated holder rather than directly under `host` because
    /// an out-of-proc handler (e.g. Adobe PDF) does not destroy its window immediately even after
    /// `Unload()`/`Release()`. If the holder is `DestroyWindow`ed at destruction, the handler
    /// window under it is cleaned up with it.
    ///
    /// The holder is **created hidden**. Whether to show it is decided by the UI after it receives
    /// the completion (so that a display that succeeded late, after the deadline passed and it was
    /// abandoned, is not shown in the pane).
    ///
    /// # Safety
    /// Call it from a worker thread that has initialized an STA.
    pub unsafe fn create_hosted_handler(
        host: isize,
        clsid: u128,
        file_path: &Path,
        rect: RECT,
        holder_out: &AtomicIsize,
    ) -> windows::core::Result<ComHosted> {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance,
        };
        use windows::core::{GUID, Interface};

        unsafe {
            let guid = GUID::from_u128(clsid);
            // Many preview handlers are registered on the assumption that they run isolated in a
            // prevhost.exe surrogate (LOCAL_SERVER) (DllSurrogate in the AppID), and creating them
            // in-proc makes DoPreview fail (e.g. the Adobe PDF Preview Handler gives E_FAIL). As
            // Explorer does, prefer the surrogate, and fall to in-proc only for handlers with no
            // surrogate registered. **Specifying both flags at once is not possible, because COM
            // prefers INPROC.**
            let obj: windows::core::IUnknown =
                match CoCreateInstance(&guid, None, CLSCTX_LOCAL_SERVER) {
                    Ok(o) => o,
                    Err(_) => CoCreateInstance(&guid, None, CLSCTX_INPROC_SERVER)?,
                };
            initialize_handler_object(&obj, file_path)?;
            let handler: IPreviewHandler = obj.cast()?;

            // **Create the holder only after everything up to here is done.** The holder is a child
            // of a UI-thread window, so the moment it is created the two threads are tied together
            // and the UI side's synchronous window operations (destroying the host, and so on)
            // come to wait for this thread. The initialization above opens the file with
            // synchronous I/O (on a NAS it stalls for tens of seconds, during which messages are
            // not pumped), so if they were tied during that time the UI would stall too. The value
            // that was made is shown to the UI immediately — even if it stalls beyond this point
            // (`DoPreview`), the UI can hide it.
            let holder = CreateWindowExW(
                Default::default(),
                w!("Static"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(HWND(host as *mut _)),
                None,
                None,
                None,
            )?;
            holder_out.store(holder.0 as isize, Ordering::Release);

            let mut hrc = RECT::default();
            let _ = GetClientRect(holder, &mut hrc);
            let hosted = (|| -> windows::core::Result<()> {
                handler.SetWindow(holder, &hrc)?;
                handler.SetRect(&hrc)?;
                handler.DoPreview()?;
                Ok(())
            })();
            match hosted {
                Ok(()) => Ok(ComHosted { handler, holder }),
                Err(e) => {
                    let _ = handler.Unload();
                    let _ = DestroyWindow(holder);
                    Err(e)
                }
            }
        }
    }

    /// Initializes the COM object of a preview handler with the initialization interface it
    /// supports.
    ///
    /// It tries `IInitializeWithFile` (a real file path) → `IInitializeWithItem` (`IShellItem`) →
    /// `IInitializeWithStream` (`IStream`) in that order, and returns `E_NOINTERFACE` if the
    /// handler implements none of them (Adobe implements only Stream). Everything is opened
    /// read-only (`STGM_READ`).
    ///
    /// # Safety
    /// Call it from a thread that has initialized an STA.
    unsafe fn initialize_handler_object(
        obj: &windows::core::IUnknown,
        file_path: &Path,
    ) -> windows::core::Result<()> {
        use windows::Win32::Foundation::E_NOINTERFACE;
        use windows::Win32::System::Com::STGM_READ;
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IInitializeWithFile, IInitializeWithStream,
        };
        use windows::Win32::UI::Shell::{
            IInitializeWithItem, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
        };
        use windows::core::Interface;

        unsafe {
            let wide: Vec<u16> = file_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let path_pcwstr = PCWSTR(wide.as_ptr());

            // 1. IInitializeWithFile (the most common; passes a real file path directly).
            if let Ok(init) = obj.cast::<IInitializeWithFile>() {
                return init.Initialize(path_pcwstr, STGM_READ.0);
            }

            // 2. IInitializeWithItem (via IShellItem).
            if let Ok(init) = obj.cast::<IInitializeWithItem>() {
                let item: IShellItem = SHCreateItemFromParsingName(path_pcwstr, None)?;
                return init.Initialize(&item, STGM_READ.0);
            }

            // 3. IInitializeWithStream (via a read-only IStream).
            if let Ok(init) = obj.cast::<IInitializeWithStream>() {
                let stream = SHCreateStreamOnFileEx(
                    path_pcwstr,
                    STGM_READ.0,
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
                    false,
                    None,
                )?;
                return init.Initialize(&stream, STGM_READ.0);
            }

            Err(E_NOINTERFACE.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::RecvTimeoutError;

    const A: u128 = 0xA;
    const B: u128 = 0xB;

    #[test]
    fn loading_session_times_out_and_quarantines_clsid() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!("should start")
        };
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT - Duration::from_millis(1)),
            None
        );
        assert!(!t.is_quarantined(A));
        assert_eq!(t.on_tick(t0 + HANDLER_TIMEOUT), Some(id));
        assert!(t.is_quarantined(A));
        assert!(!t.is_quarantined(B));
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
    }

    #[test]
    fn late_completion_after_timeout_is_disposed_and_lifts_quarantine() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!("should start")
        };
        t.on_tick(t0 + HANDLER_TIMEOUT);
        // Even if it succeeds late, it is not shown (the fallback is already displayed).
        assert_eq!(t.on_done(id, true), DoneAction::Discard);
        assert!(!t.is_quarantined(A));
        assert!(matches!(t.begin(A, t0), Begin::Start(_)));
    }

    #[test]
    fn one_returning_session_lifts_quarantine_for_its_clsid() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(other) = t.begin(B, t0) else {
            panic!()
        };
        t.on_tick(t0 + HANDLER_TIMEOUT);
        assert!(t.is_quarantined(A) && t.is_quarantined(B));

        assert_eq!(t.on_done(first, false), DoneAction::Discard);
        assert!(!t.is_quarantined(A), "once one returns, A is running");
        assert!(
            t.is_quarantined(B),
            "the quarantine of another handler remains"
        );
        assert_eq!(t.on_done(other, false), DoneAction::Discard);
        assert!(!t.is_quarantined(B));
    }

    /// Even with several abandoned sessions for the same handler, once one returns the quarantine
    /// is lifted entirely. Under a limit of 1, two are not lined up through `begin`, so they are
    /// pushed into the table directly to pin this down (insurance for when the limit is raised).
    #[test]
    fn one_returning_session_lifts_quarantine_even_with_several_hung() {
        let mut t = SessionTable::default();
        t.hung.insert(1, A);
        t.hung.insert(2, A);
        t.hung.insert(3, B);
        assert_eq!(t.on_done(1, true), DoneAction::Discard);
        assert!(!t.is_quarantined(A), "does not wait for the other one");
        assert!(t.is_quarantined(B));
        assert_eq!(t.on_done(2, true), DoneAction::Discard);
    }

    #[test]
    fn completion_for_replaced_session_is_not_shown() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(second) = t.begin(B, t0) else {
            panic!()
        };
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        assert_eq!(t.on_done(second, true), DoneAction::Show);

        // A completion after the content was replaced by a non-handler is not shown either.
        let Begin::Start(third) = t.begin(A, t0) else {
            panic!()
        };
        t.release_current();
        assert_eq!(t.on_done(third, true), DoneAction::Discard);
    }

    #[test]
    fn replaced_but_hung_session_still_quarantines() {
        // If the replaced side does not return by the deadline, the next creation for the same
        // surrogate will hang too.
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(_first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(_second) = t.begin(B, t0) else {
            panic!()
        };
        t.release_current();
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT),
            None,
            "it is not shown, so no switch is needed"
        );
        assert!(t.is_quarantined(A));
        assert!(t.is_quarantined(B));
    }

    #[test]
    fn abandoned_session_never_quarantines() {
        // A session whose worker could not be started never gets a completion. If it remained in
        // the table of deadlines, that CLSID would be quarantined permanently once the deadline
        // passed.
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!()
        };
        t.abandon(id);
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
        assert_eq!(t.on_tick(t0 + HANDLER_TIMEOUT), None);
        assert!(!t.is_quarantined(A));
    }

    #[test]
    fn failed_completion_falls_back() {
        let mut t = SessionTable::default();
        let Begin::Start(id) = t.begin(A, Instant::now()) else {
            panic!()
        };
        assert_eq!(t.on_done(id, false), DoneAction::Fallback);
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
    }

    #[test]
    fn quarantined_clsid_skips_loading() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        t.on_tick(t0 + HANDLER_TIMEOUT);
        assert_eq!(t.begin(A, t0 + HANDLER_TIMEOUT), Begin::Quarantined);
        assert!(
            !t.is_watching(),
            "no deadline is set while quarantined (no thread is started)"
        );
        assert!(matches!(t.begin(B, t0), Begin::Start(_)));
    }

    // ─── The limit on concurrent creations of the same handler (#2482) ───

    #[test]
    fn second_load_of_same_clsid_is_deferred_until_first_returns() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        assert_eq!(
            t.begin(A, t0),
            Begin::Deferred,
            "does not start while the earlier one is running"
        );
        assert_eq!(
            t.begin(A, t0),
            Begin::Deferred,
            "a later request overwrites the held-back one"
        );
        assert_eq!(t.current(), None);
        assert_eq!(t.poll_pending(t0), Pending::Waiting);

        // The earlier one has been replaced so it is not shown, but a slot opened, so the
        // held-back request starts.
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        let Pending::Start(latest) = t.poll_pending(t0) else {
            panic!("the held-back request starts when the earlier one returns")
        };
        assert_eq!(t.current(), Some(latest));
        assert_eq!(
            t.poll_pending(t0),
            Pending::Idle,
            "the held-back request starts only once"
        );
        assert_eq!(t.on_done(latest, true), DoneAction::Show);
    }

    #[test]
    fn deferred_request_falls_back_when_occupant_times_out() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        assert_eq!(t.begin(A, t0), Begin::Deferred);
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT),
            None,
            "what should be shown is the held-back side, so no session switch"
        );
        assert_eq!(t.poll_pending(t0 + HANDLER_TIMEOUT), Pending::Quarantined);
        assert_eq!(t.poll_pending(t0 + HANDLER_TIMEOUT), Pending::Idle);
        assert!(!t.is_watching());
    }

    /// Even if selections keep being sent to a hung handler until the deadline, only the limit's
    /// worth is abandoned (the acceptance criterion).
    #[test]
    fn rapid_selection_on_hung_handler_abandons_at_most_cap() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let mut last = t0;
        for i in 0..50 {
            last = t0 + Duration::from_millis(i * 280);
            t.begin(A, last);
        }
        assert!(t.loading.len() <= MAX_LOADING_PER_CLSID, "not lined up");
        // Watch at **a time past the deadline of every request**. Looking only at the first
        // deadline would count just one expiry even without a limit.
        t.on_tick(last + HANDLER_TIMEOUT);
        assert_eq!(t.hung.len(), MAX_LOADING_PER_CLSID);
        assert!(!t.is_watching());
    }

    #[test]
    fn other_clsid_is_not_deferred() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        assert!(matches!(t.begin(B, t0), Begin::Start(_)));
    }

    #[test]
    fn release_drops_deferred_request() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        assert_eq!(t.begin(A, t0), Begin::Deferred);
        t.release_current();
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        assert_eq!(
            t.poll_pending(t0),
            Pending::Idle,
            "a request that was let go is not started"
        );
        assert!(!t.is_watching());
    }

    // ─── The worker ───

    /// A fake loader that holds creation until a signal arrives.
    struct GatedLoader {
        gate: Receiver<bool>,
        unloaded: Arc<AtomicBool>,
    }

    struct FakeHosted {
        unloaded: Arc<AtomicBool>,
    }

    impl HostedOps for FakeHosted {
        fn set_rect(&self, _: RECT) {}
        fn set_focus(&self) {}
        fn unload(self: Box<Self>) {
            self.unloaded.store(true, Ordering::SeqCst);
        }
    }

    impl HandlerLoader for GatedLoader {
        fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
            match self.gate.recv() {
                Ok(true) => Some(Box::new(FakeHosted {
                    unloaded: self.unloaded,
                })),
                _ => None,
            }
        }
    }

    fn gated() -> (Sender<bool>, Box<GatedLoader>, Arc<AtomicBool>) {
        let (gate_tx, gate) = channel();
        let unloaded = Arc::new(AtomicBool::new(false));
        (
            gate_tx,
            Box::new(GatedLoader {
                gate,
                unloaded: unloaded.clone(),
            }),
            unloaded,
        )
    }

    /// With creation held at the gate, **`start` returning at all** is the proof that it "does not
    /// wait" (an implementation that waits would hang here forever). The elapsed time is not
    /// asserted — on a heavily loaded machine starting the thread alone takes several hundred ms,
    /// and that turns it into a check on latency (#1689).
    #[test]
    fn blocking_loader_does_not_block_start() {
        let (gate, loader, _) = gated();
        let (done_tx, done_rx) = channel();
        let session = HandlerSession::start(
            1,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout),
            "does not complete while held"
        );
        assert_eq!(session.outcome(), Outcome::Pending);
        gate.send(true).unwrap();
        done_rx
            .recv_timeout(ASYNC_RESULT_TIMEOUT)
            .expect("the completion arrives after the signal");
        assert_eq!(session.outcome(), Outcome::Ok);
    }

    /// The disposal of a hung worker returning at all is the proof that it "does not wait" (same as
    /// above).
    #[test]
    fn dispose_of_hung_session_returns_immediately() {
        let (gate, loader, unloaded) = gated();
        let (done_tx, done_rx) = channel();
        let mut session = HandlerSession::start(
            2,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        session.dispose();
        drop(session);
        assert!(!unloaded.load(Ordering::SeqCst));
        // When it comes back, it picks up the Unload posted earlier and cleans up.
        gate.send(true).unwrap();
        done_rx
            .recv_timeout(ASYNC_RESULT_TIMEOUT)
            .expect("completion");
        crate::tests::wait::until(|| unloaded.load(Ordering::SeqCst), "Unload after returning");
    }

    #[test]
    fn failed_load_reports_failure() {
        let (gate, loader, _) = gated();
        let (done_tx, done_rx) = channel();
        let session = HandlerSession::start(
            3,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        gate.send(false).unwrap();
        done_rx
            .recv_timeout(ASYNC_RESULT_TIMEOUT)
            .expect("completion");
        assert_eq!(session.outcome(), Outcome::Failed);
    }
}
