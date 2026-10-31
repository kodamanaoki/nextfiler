//! The synchronous bridge to the owned runtime (#539 / #1324).
//!
//! SFTP bridges the async of russh to the synchronous [`FileSystem`](crate::domain::FileSystem)
//! contract by running `block_on` on a dedicated tokio runtime that the provider owns. There are
//! two kinds of calling thread:
//!
//! - **A plain OS thread of the JobManager** — it is outside the runtime context, so it may simply
//!   `block_on` on the owned runtime.
//! - **The UI thread** — the app runs under `#[tokio::main]` (i.e. `rt.block_on(async { .. })`), so
//!   the UI thread is **always driving the runtime**. Calling `Runtime::block_on` here panics with
//!   "Cannot start a runtime from within a runtime", and since the panic cannot be unwound across
//!   the Win32 FFI, the whole process aborts (#1324).
//!
//! There is more than one route that calls a synchronous API from the UI thread — `clipboardcopy`
//! (#874) and the drag & drop to the outside (#597) both call
//! [`FileSystem::get_item`](crate::domain::FileSystem::get_item) synchronously on the UI thread for
//! each selected item — so instead of avoiding it at each entry point, it is absorbed **here, the
//! convergence point of the bridge** (a guard per entry point recurs every time an entry point is
//! added).
//!
//! The other async file systems do not fall into this trap because the cloud ones
//! (WebDAV/S3/Graph/GDrive/Box/Dropbox) have already done the same workaround through
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async), and FTP (suppaftp) is
//! synchronous and never involves tokio in the first place. SFTP was the only one that called
//! `block_on` directly on its own runtime.
//!
//! The same context problem exists for **dropping the runtime** (#2350). The owned runtime is
//! handed out as an `Arc` from [`SftpConnections`](super::connections::SftpConnections) to the
//! provider, the Reader and the Writer, and where the last reference drops depends on the route —
//! at shutdown it drops together with the shared services inside the UI thread's
//! `#[tokio::main]`. Dropping a plain `Runtime` there panics in its shutdown wait with "Cannot drop
//! a runtime in a context where blocking is not allowed", and again aborts across the FFI. Instead
//! of avoiding it per drop route, it is absorbed in the `Drop` of the owning type [`SftpRuntime`].

use std::future::Future;
use std::ops::Deref;
use tokio::runtime::Runtime;

/// The owned runtime of SFTP. It works whatever context it is dropped in (#2350).
///
/// When it drops in a context that is driving a runtime (`Handle::try_current()` succeeds), it is
/// stopped **without waiting**, with [`Runtime::shutdown_background`], because a waiting drop
/// panics there. In any other context it stays an ordinary drop (waiting for the blocking tasks to
/// finish).
///
/// The non-waiting side does not join the worker threads and also cuts off the running russh
/// session tasks. Only shutdown lands there today, so there is no practical harm, but if a route
/// is added that releases the last reference on the running UI thread (such as clearing the whole
/// connection cache), assume that it stops before the cleanup of the sessions is finished.
pub(crate) struct SftpRuntime(Option<Runtime>);

impl SftpRuntime {
    pub(crate) fn new(runtime: Runtime) -> Self {
        Self(Some(runtime))
    }
}

impl Deref for SftpRuntime {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        // It becomes `None` only inside `drop`.
        self.0.as_ref().expect("SftpRuntime used after drop")
    }
}

impl Drop for SftpRuntime {
    fn drop(&mut self) {
        let Some(runtime) = self.0.take() else {
            return;
        };
        // As with `block_on`, this cannot be told apart from a context that only holds a handle
        // through `Runtime::enter()`, so it falls to the safe side (does not wait).
        if tokio::runtime::Handle::try_current().is_ok() {
            runtime.shutdown_background();
        } else {
            drop(runtime);
        }
    }
}

/// Runs `fut` synchronously on `runtime`. If the calling thread is driving a runtime, the work is
/// set aside onto a scratch thread outside the context and waited for.
///
/// A panic on the scratch thread is passed on to the caller as it is with
/// [`resume_unwind`](std::panic::resume_unwind) (the payload is not squashed).
pub(crate) fn block_on<F>(runtime: &Runtime, fut: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    // `Handle::try_current()` succeeds on a thread that is "driving" the runtime, and also on a
    // thread that only holds a handle through `Runtime::enter()`. The latter does not panic even
    // if it calls `Runtime::block_on`, but there is no way to tell them apart, so it falls to the
    // safe side (the scratch thread).
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| runtime.block_on(fut))
                .join()
                .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
        })
    } else {
        runtime.block_on(fut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::runtime::Builder;

    fn multi_thread_runtime() -> SftpRuntime {
        SftpRuntime::new(
            Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap(),
        )
    }

    /// The route where the last reference drops on the UI thread at shutdown (inside
    /// `#[tokio::main]`) (#2350). A plain `Runtime` would panic with "Cannot drop a runtime in a
    /// context where blocking is not allowed".
    #[tokio::test]
    async fn dropping_sftp_runtime_inside_async_context_does_not_panic() {
        let runtime = multi_thread_runtime();
        runtime.spawn(async { tokio::time::sleep(Duration::from_secs(60)).await });
        drop(runtime);
    }

    /// In a context outside the runtime (a job thread and the like) it still waits for shutdown as
    /// before — it must not fall uniformly to the non-waiting drop.
    #[test]
    fn dropping_sftp_runtime_outside_async_context_waits_for_blocking_tasks() {
        let runtime = multi_thread_runtime();
        let finished = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let flag = finished.clone();
        runtime.spawn_blocking(move || {
            started_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        });
        started_rx.recv().unwrap();
        drop(runtime);
        assert!(
            finished.load(Ordering::SeqCst),
            "drop outside a runtime context must wait for blocking tasks"
        );
    }
}
