//! SFTP transfer streams (#539).
//!
//! Bridges the async [`russh_sftp::client::fs::File`] to the synchronous [`std::io::Read`] /
//! [`std::io::Write`]. Each chunk is run with [`blocking::block_on`](super::blocking::block_on)
//! on the tokio runtime owned by the provider. During a transfer a [`SessionLease`] occupies one
//! connection, and when the stream is dropped the session returns to the pool if it is healthy
//! (on an I/O failure [`SessionLease::poison`] suppresses the return).
//!
//! The context of the calling thread is checked per chunk because this code **can be exposed to
//! the UI thread** (#1324). The readers confirmed so far — the job thread, and the OS RPC worker
//! thread that carries `IStream::Read` for delayed rendering (#597/#874) — are both outside the
//! runtime, but the callers of `open_read` are scattered across layers and there is no way to
//! guarantee permanently that "it never comes from the UI thread". Since the same bridge on the
//! [`provider`](super::provider) side was in fact called from the UI thread, leaving a plain
//! `Runtime::block_on` only here would let the same abort recur through another entry point. The
//! check costs one `Handle::try_current()` and does not affect streaming on the job thread.

use crate::domain::connection_provider::SessionLease;
use crate::domain::error::ErrorDetail;
use crate::infrastructure::sftp_filesystem::blocking;
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::session::SftpSession;
use russh_sftp::client::fs::File;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The reader for downloading an SFTP file.
///
/// Mind the field order: `file` is declared before `lease`, so that on drop **the file is closed
/// first** and only then is the session returned to the pool (the `Drop` of [`File`] releases the
/// server-side handle with `close_nowait`).
pub(crate) struct SftpReader {
    runtime: Arc<SftpRuntime>,
    file: File,
    lease: SessionLease<SftpSession>,
}

impl SftpReader {
    pub(crate) fn new(
        runtime: Arc<SftpRuntime>,
        file: File,
        lease: SessionLease<SftpSession>,
    ) -> Self {
        Self {
            runtime,
            file,
            lease,
        }
    }
}

impl Read for SftpReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match blocking::block_on(&self.runtime, self.file.read(buf)) {
            Ok(n) => Ok(n),
            Err(e) => {
                // An I/O failure breaks the session. It is not returned to the pool (the next
                // transfer reconnects).
                self.lease.poison();
                Err(e)
            }
        }
    }
}

/// The writer for uploading an SFTP file.
///
/// Writes each chunk to the [`File`] opened by `open_write` (`CREATE | TRUNCATE | WRITE`), running
/// it with `block_on` through the synchronous [`Write`]. As with [`SftpReader`], mind the field
/// order: `file` is declared before `lease`, so that on drop **the file is closed first** and only
/// then is the session returned to the pool.
///
/// `write` checks the [`cancellation_token`](Self::cancel) every time; if cancellation has been
/// requested, it treats that as an I/O failure, [`poison`](SessionLease::poison)s the lease, and
/// then returns an abort error (a half-way session is not returned to the pool).
///
/// # `flush` exists to detect errors (not for data durability)
///
/// With russh-sftp, at the moment `write` is called the WRITE packet is put on the send queue,
/// ordered before the CLOSE that `close_nowait` sends on `Drop` (a background task flushes the same
/// channel in order). Even if the writer is dropped **healthy** without a `flush` after the
/// transfer, the session stays alive in the pool, so the sending completes and no data is lost.
/// The purpose of `flush` is therefore **to wait for the write acknowledgement (ack) and detect a
/// server-side error**. The common layer's cross-FS loop always calls `flush` after a transfer and
/// propagates the error.
pub(crate) struct SftpWriter {
    runtime: Arc<SftpRuntime>,
    file: File,
    lease: SessionLease<SftpSession>,
    /// The cumulative number of bytes written so far (for the progress callback).
    written: u64,
    /// The progress callback that reports the confirmed byte count (`None` means no reporting).
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// The cancellation token used to abort between chunks (`None` means never abort).
    cancel: Option<Arc<AtomicBool>>,
}

impl SftpWriter {
    pub(crate) fn new(
        runtime: Arc<SftpRuntime>,
        file: File,
        lease: SessionLease<SftpSession>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            runtime,
            file,
            lease,
            written: 0,
            progress,
            cancel,
        }
    }

    /// `true` if cancellation has been requested.
    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }
}

impl Write for SftpWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            // Treated as an I/O failure: a half-way (broken) session is not returned to the pool.
            self.lease.poison();
            // Do not use `ErrorKind::Interrupted`: `Write::write_all` treats it as a signal to
            // "retry", and with the cancellation still raised it would loop forever. The abort is
            // returned with a kind that is not retried (`Other`). Disconnect kinds
            // (ConnectionReset and the like) are avoided too, so as not to trigger the pool's
            // automatic reconnection by mistake.
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        match blocking::block_on(&self.runtime, self.file.write(buf)) {
            Ok(n) => {
                self.written += n as u64;
                if let Some(cb) = &self.progress {
                    cb(self.written);
                }
                Ok(n)
            }
            Err(e) => {
                self.lease.poison();
                Err(e)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match blocking::block_on(&self.runtime, self.file.flush()) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.lease.poison();
                Err(e)
            }
        }
    }
}
