//! Waits on another thread for a launched external process to exit, and notifies (#1458).
//!
//! Used in editing a remote file, to close the session (the temporary copy and the watch) when the
//! editor is closed. What is waited on is the process handle, and `WaitForMultipleObjects` is given
//! **two handles, the process and a stop event**. Thanks to the stop event, the wait can be
//! stopped at any time for the app's own reasons (closing the session first, quitting the app) —
//! if only the process were waited on with `INFINITE`, the thread would not return until the editor
//! is closed, and the join in `Drop` would freeze the UI thread.
//!
//! The notification is given **only when the process side was signaled first**. When it exits
//! through the stop, `on_exit` is not called (the side that closes does its own cleanup, so it is
//! not closed twice).
//!
//! # Handling of Send
//!
//! `stop_event` is held as an `isize`, not a `HANDLE` (the same as [`DirectoryWatcher`]; no
//! `unsafe impl Send` is written and the automatic derivation is relied on). The only operation
//! done from another thread is `SetEvent`, which is thread-safe. The process handle is also turned
//! into an integer and handed to the worker (`HANDLE` is not `Send`), and the worker turns it back
//! into an [`Owned`] and closes it after the wait is over. The stop event is not handed to the
//! worker, and `Drop` closes it after the join — if the worker closed it first, a `SetEvent` right
//! after the worker ended naturally could go to a handle value that has already been reused.
//!
//! [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher

use std::thread::JoinHandle;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{Owned, PCWSTR};

/// The handle of the thread that waits for a process to exit. `Drop` stops the wait and joins.
pub struct ProcessExitWaiter {
    /// A manual-reset event that tells the worker to stop (the raw handle is held as an `isize`).
    stop_event: isize,
    thread: Option<JoinHandle<()>>,
}

impl ProcessExitWaiter {
    /// Starts a thread that waits for `process` to exit. When the process exits, `on_exit` is
    /// called once on the worker thread. Pass an `on_exit` that is as light as posting a
    /// notification to the UI (a closure that builds an `AppMessage` on the presentation side and
    /// posts it is assumed).
    ///
    /// `Err` when the event or the thread could not be created (`process` is closed as it is).
    pub fn new(
        process: Owned<HANDLE>,
        on_exit: Box<dyn FnOnce() + Send>,
    ) -> windows::core::Result<Self> {
        // SAFETY: The arguments are the defaults (no attributes, manual reset, non-signaled,
        // unnamed).
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        let stop_raw = stop_event.0 as isize;
        // `HANDLE` is not `Send` (a raw pointer), so the process handle is also turned into an
        // integer and handed to the worker. Ownership moves to the worker (it is not dropped here),
        // and the worker turns it back into an `Owned` and closes it. The only operations done on
        // another thread are the wait and `CloseHandle`, and neither has thread affinity.
        let process_raw = std::mem::ManuallyDrop::new(process).0 as isize;

        let spawned = std::thread::Builder::new()
            .name("process-exit-wait".to_string())
            .spawn(move || {
                // SAFETY: A process handle, not yet closed, that `new` handed over with its
                // ownership.
                let process = unsafe { Owned::new(HANDLE(process_raw as *mut _)) };
                let handles = [*process, HANDLE(stop_raw as *mut _)];
                // SAFETY: Both are valid handles. This thread owns `process`, and the stop event is
                //         not closed until `Drop` joins this thread.
                let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                // `process` is dropped at the end of this closure, and the handle is closed.
                if wait == WAIT_OBJECT_0 {
                    on_exit();
                }
            });
        match spawned {
            Ok(thread) => Ok(Self {
                stop_event: stop_raw,
                thread: Some(thread),
            }),
            Err(e) => {
                // SAFETY: The thread did not start, so only this side still holds both the event
                //         and the process handle. The closure captured only integers, so unless we
                //         close here the process handle leaks (`ManuallyDrop` removed the Drop of
                //         the `Owned`).
                unsafe {
                    let _ = CloseHandle(stop_event);
                    let _ = CloseHandle(HANDLE(process_raw as *mut _));
                }
                Err(windows::core::Error::new(
                    windows::Win32::Foundation::WIN32_ERROR(e.raw_os_error().unwrap_or(0) as u32)
                        .to_hresult(),
                    format!("could not start the thread that waits for the process to exit: {e}"),
                ))
            }
        }
    }
}

impl Drop for ProcessExitWaiter {
    /// Stops the wait and joins. `on_exit` is not called.
    fn drop(&mut self) {
        let stop = HANDLE(self.stop_event as *mut _);
        // SAFETY: This Drop is the only place that closes the event, and it is not closed yet.
        //         `SetEvent` is thread-safe.
        unsafe {
            let _ = SetEvent(stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: The worker has been joined, i.e. nobody uses the event any more.
        unsafe {
            let _ = CloseHandle(stop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::process_launch::{spawn_tracked, to_wide};
    use std::ffi::OsStr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_CREATION_FLAGS, TerminateProcess,
    };

    /// Launches without showing a console window (`CREATE_NO_WINDOW`).
    fn spawn(command: &str) -> Owned<HANDLE> {
        let mut line = to_wide(OsStr::new(command));
        spawn_tracked(&mut line, None, PROCESS_CREATION_FLAGS(0x0800_0000))
            .expect("cmd.exe can be launched")
    }

    /// When a process launched with tracking ends, `on_exit` is called within the deadline.
    /// An implementation that does not wait for the exit / does not call the notification fails
    /// because the receive times out at the deadline.
    #[test]
    fn tracked_spawn_signals_exit() {
        let process = spawn("cmd.exe /c exit 0");
        let (tx, rx) = mpsc::channel();
        let _waiter = ProcessExitWaiter::new(
            process,
            Box::new(move || {
                let _ = tx.send(());
            }),
        )
        .expect("a waiter can be created");
        rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the process exit is notified within the deadline");
    }

    /// The wait on a long-lived process stops on `Drop` (the join returns), and `on_exit` is not
    /// called. An implementation that does not include the stop event in the wait never returns
    /// from the join and fails at the deadline.
    #[test]
    fn drop_stops_waiter_without_calling_on_exit() {
        let process = spawn("cmd.exe /c ping -n 30 127.0.0.1 >nul");
        // For cleanup, duplicate and keep a handle to the same process, separate from the `process`
        // handed to the waiter.
        let mut duplicate = HANDLE::default();
        // SAFETY: Duplicates a valid `process` within the current process.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                *process,
                GetCurrentProcess(),
                &mut duplicate,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .expect("the handle can be duplicated");
        }
        // SAFETY: A handle obtained by duplication, which we are responsible for closing.
        let duplicate = unsafe { Owned::new(duplicate) };

        let called = Arc::new(AtomicBool::new(false));
        let flag = called.clone();
        let waiter = ProcessExitWaiter::new(
            process,
            Box::new(move || flag.store(true, Ordering::SeqCst)),
        )
        .expect("a waiter can be created");

        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            drop(waiter);
            let _ = done_tx.send(());
        });
        let joined = done_rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT);

        // Cleanup (before the assert, so that a long-lived process is not left behind even on
        // failure). SAFETY: `duplicate` is a valid process handle.
        unsafe {
            let _ = TerminateProcess(*duplicate, 1);
        }

        joined.expect("the join of Drop returns within the deadline");
        assert!(
            !called.load(Ordering::SeqCst),
            "on_exit is not called when exiting through the stop"
        );
    }
}
