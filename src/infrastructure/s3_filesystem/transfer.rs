//! The transfer streams of S3 (#407). They bridge synchronous [`Read`] / [`Write`] and async HTTP.
//!
//! - **Download (`GetObject`)**: reuses [`spawn_streaming_download`], shared with the cloud FSs
//!   (the same as WebDAV).
//! - **Upload**: a small one is a single `PutObject`; a large one (or one of unknown size) is a
//!   multipart upload.
//!
//! # Why "buffer first, then decide"
//!
//! The writer of WebDAV can stream the body into a `PUT` as it is, but S3 requires **the hash of
//! the body** in `x-amz-content-sha256`. It cannot be computed while streaming, so there are two
//! options:
//!
//! 1. Use `UNSIGNED-PAYLOAD` (leave the body out of what is signed).
//! 2. Buffer one unit to send and then take the hash.
//!
//! This implementation **takes 2**. `UNSIGNED-PAYLOAD` is a relaxation that presupposes HTTPS; it
//! may be rejected by an S3-compatible server over plain HTTP (such as a MinIO development
//! setup), and the integrity of the body is no longer protected by the signature. A multipart
//! upload buffers part by part anyway, so the practical additional cost is only "the memory for
//! one part".
//!
//! # Part size
//!
//! An S3 multipart upload has the constraints **at least 5 MiB except for the last part** and **at
//! most 10,000 parts**. When the size is known, `ceil(size / 10000)` is taken as the lower bound
//! again so that even a large file does not hit the limit on the number of parts (with a fixed
//! 8 MiB it would top out at 80 GiB).

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::s3_filesystem::client::S3Client;
use crate::infrastructure::s3_filesystem::error::to_io_error;
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The minimum part size of an S3 multipart upload (except for the last part).
const MIN_PART_SIZE: usize = 5 * 1024 * 1024;
/// The default part size. It is taken slightly larger than the minimum of 5 MiB to keep the number
/// of round trips down.
const DEFAULT_PART_SIZE: usize = 8 * 1024 * 1024;
/// The maximum number of parts of an S3 multipart upload.
const MAX_PARTS: u64 = 10_000;

/// Decides the part size from the size hint.
///
/// The default if the size is unknown. If known, it is rounded up to the smallest multiple of
/// 8 MiB that satisfies "fits in 10,000 parts".
pub(crate) fn part_size_for(size_hint: Option<u64>) -> usize {
    let Some(size) = size_hint else {
        return DEFAULT_PART_SIZE;
    };
    let required = size.div_ceil(MAX_PARTS).max(MIN_PART_SIZE as u64);
    let blocks = required.div_ceil(DEFAULT_PART_SIZE as u64).max(1);
    (blocks * DEFAULT_PART_SIZE as u64) as usize
}

/// Returns the response body of `GetObject` as a synchronous [`Read`].
///
/// A non-2xx is mapped to an error before the body is read (so S3's error XML is not handed over
/// as the content). The check finishes before [`spawn_streaming_download`] returns, so a failure
/// surfaces here (#1864).
pub(crate) fn open_read(
    request: RequestBuilder,
    context: String,
) -> Result<Box<dyn Read + Send>, AppError> {
    spawn_streaming_download(request, move |response| async move {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(to_io_error(status, &body, &context))
        }
    })
}

/// An instruction sent to the upload thread.
enum UploadCommand {
    /// One part (or the whole body of a simple PUT).
    Chunk(Vec<u8>),
    /// Sending is complete. It may be finalized.
    Finish,
}

/// The writer for uploading to S3.
///
/// `write` buffers up to the size decided by [`part_size_for`], and each time it fills, hands it
/// to the upload thread and waits for the ACK (backpressure). `flush` sends the rest and
/// finalizes, and propagates a server-side error here (the same contract as the writers of WebDAV
/// / FTP).
pub(crate) struct S3Writer {
    /// The bytes not yet sent (accumulated up to the part size).
    buffer: Vec<u8>,
    part_size: usize,
    /// The instructions to the upload thread. `None` means finalized.
    tx: Option<std::sync::mpsc::SyncSender<UploadCommand>>,
    /// The completion ACK of one part (backpressure).
    ack: std::sync::mpsc::Receiver<io::Result<()>>,
    /// The result of finalizing.
    done: std::sync::mpsc::Receiver<io::Result<()>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl S3Writer {
    /// Starts the upload thread and returns a writer that writes to it.
    ///
    /// If "the first chunk arrives and it is also the last", the thread issues a single
    /// `PutObject`; otherwise it switches to a multipart upload. **Even when the size is unknown,
    /// a small content becomes a simple PUT** (avoiding the waste of starting a multipart upload
    /// and ending with one part).
    ///
    /// `part_size` is decided by [`part_size_for`] (it takes the decided value, not the size hint,
    /// so that tests can inject a small value).
    pub(crate) fn start(
        client: Arc<S3Client>,
        bucket: String,
        key: String,
        part_size: usize,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        // Allow one more to be received ahead, to keep the writer one step ahead of the sending.
        let (tx, rx) = std::sync::mpsc::sync_channel::<UploadCommand>(1);
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<io::Result<()>>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<io::Result<()>>();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(ErrorDetail::with_diagnostic(
                        "error-detail-client-start-failed",
                        format!("Tokio runtime for the S3 upload: {e}"),
                    )
                    .into_io(io::ErrorKind::Other)));
                    return;
                }
            };
            let outcome = rt.block_on(upload_loop(&client, &bucket, &key, rx, &ack_tx));
            let _ = done_tx.send(outcome);
        });

        Self {
            buffer: Vec::with_capacity(part_size.min(DEFAULT_PART_SIZE)),
            part_size,
            tx: Some(tx),
            ack: ack_rx,
            done: done_rx,
            written: 0,
            progress,
            cancel,
            finalized: false,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// Sends one accumulated part and waits for completion (backpressure).
    fn send_chunk(&mut self, chunk: Vec<u8>) -> io::Result<()> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "S3 upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other));
        };
        if tx.send(UploadCommand::Chunk(chunk)).is_err() {
            // The receiving side is gone, i.e. the upload failed and ended. Take out the real cause
            // via the finalization.
            return Err(self.take_failure());
        }
        match self.ack.recv() {
            Ok(result) => result,
            Err(_) => Err(self.take_failure()),
        }
    }

    /// Takes out the failure reason of the upload thread.
    fn take_failure(&mut self) -> io::Error {
        self.finalized = true;
        self.tx.take();
        match self.done.recv() {
            Ok(Err(e)) => e,
            _ => ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "the S3 upload ended without reporting a result",
            )
            .into_io(io::ErrorKind::Other),
        }
    }

    /// Sends the rest, finalizes, and propagates the server-side error.
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        let remaining = std::mem::take(&mut self.buffer);
        // **Send it even when empty.** A 0-byte file does not get its object created unless it
        // passes through here (the same mistake as #1080, where the same type of silent failure
        // was hit on Dropbox).
        self.send_chunk(remaining)?;

        self.finalized = true;
        if let Some(tx) = self.tx.as_ref()
            && tx.send(UploadCommand::Finish).is_err()
        {
            return Err(self.take_failure());
        }
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            Err(_) => Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "the S3 upload thread ended without reporting a result",
            )
            .into_io(io::ErrorKind::Other)),
        }
    }

    /// Discards a partial upload (on cancel, or when dropped without `flush`).
    ///
    /// It only drops the sending end. The upload thread sees `rx.recv()` become `Err` and
    /// **aborts the multipart upload that was started and finalizes nothing**. On the single
    /// `PutObject` route not a single byte has been sent yet, so nothing is born at the
    /// destination.
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

impl Write for S3Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` is not used because `write_all` treats it as a signal to
            // retry and loops forever (the same decision as the writers of WebDAV / FTP).
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        if self.finalized {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "S3 upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        self.buffer.extend_from_slice(buf);
        while self.buffer.len() >= self.part_size {
            let chunk: Vec<u8> = self.buffer.drain(..self.part_size).collect();
            self.send_chunk(chunk)?;
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.finalize()
    }
}

impl Drop for S3Writer {
    /// **Drop does not finalize. It aborts.**
    ///
    /// After creating a writer, the common layer (`job_manager::cross_fs_copy_items`) **returns
    /// without calling `flush()`** on a cancel or a failure of `reader.read()` (the transfer loop
    /// in `job_manager.rs`; both the `?` and the `return Err(OperationCancelled)` come before
    /// `flush()`). If `finalize()` were called here:
    ///
    /// - a writer that was never written to → **an empty `PutObject`**
    /// - a writer that was partly written → **a `PutObject` / multipart completion with partial
    ///   data**
    ///
    /// would result. S3's `PutObject` overwrites unconditionally, so **a cancel or a read failure
    /// would corrupt the existing destination into 0 bytes or partial content**. By the same
    /// decision as #1080, which closed the same type of route on Dropbox, finalizing the actual
    /// item is limited to an explicit `flush()`.
    fn drop(&mut self) {
        if !self.finalized {
            log::debug!("S3 upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

/// The body of the upload thread.
///
/// By taking the form "receive one chunk and, if it is the last, `PutObject`; when a second one
/// arrives, switch to a multipart upload", **even with an unknown size a small file needs just one
/// round trip**.
async fn upload_loop(
    client: &S3Client,
    bucket: &str,
    key: &str,
    rx: std::sync::mpsc::Receiver<UploadCommand>,
    ack: &std::sync::mpsc::Sender<io::Result<()>>,
) -> io::Result<()> {
    let mut pending: Option<Vec<u8>> = None;
    let mut upload_id: Option<String> = None;
    let mut parts: Vec<(u32, String)> = Vec::new();

    let to_io = |e: AppError| e.to_io_error(io::ErrorKind::Other);

    loop {
        let command = match rx.recv() {
            Ok(command) => command,
            // The sending end dropped without going through finalization, i.e. the writer was
            // dropped. Abort the multipart upload that was started so that no fragment is left.
            Err(_) => {
                if let Some(id) = &upload_id {
                    let _ = client.abort_multipart_upload(bucket, key, id).await;
                }
                return Err(ErrorDetail::with_diagnostic(
                    "error-detail-upload-interrupted",
                    "the S3 upload was abandoned",
                )
                .into_io(io::ErrorKind::Other));
            }
        };

        match command {
            UploadCommand::Chunk(chunk) => {
                // There is a previous chunk, i.e. it can no longer be sent as a single PUT.
                if let Some(previous) = pending.take() {
                    if upload_id.is_none() {
                        match client.create_multipart_upload(bucket, key).await {
                            Ok(id) => upload_id = Some(id),
                            Err(e) => {
                                let _ = ack.send(Err(to_io(e)));
                                return Err(ErrorDetail::with_diagnostic(
                                    "error-detail-upload-interrupted",
                                    "failed to start the S3 multipart upload",
                                )
                                .into_io(io::ErrorKind::Other));
                            }
                        }
                    }
                    let id = upload_id.as_deref().unwrap_or_default();
                    let number = parts.len() as u32 + 1;
                    match client.upload_part(bucket, key, id, number, previous).await {
                        Ok(etag) => parts.push((number, etag)),
                        Err(e) => {
                            let _ = client.abort_multipart_upload(bucket, key, id).await;
                            let error = to_io(e);
                            let _ = ack.send(Err(crate::domain::error::duplicate_io_error(&error)));
                            return Err(error);
                        }
                    }
                }
                pending = Some(chunk);
                let _ = ack.send(Ok(()));
            }
            UploadCommand::Finish => {
                let last = pending.take().unwrap_or_default();
                return match upload_id {
                    // No part was ever sent, i.e. the whole file fit in one chunk.
                    None => client.put_object(bucket, key, last).await.map_err(to_io),
                    Some(id) => {
                        // The last part may be under 5 MiB. If it is empty, it is not sent (S3 does
                        // not accept a 0-byte part).
                        if !last.is_empty() {
                            let number = parts.len() as u32 + 1;
                            match client.upload_part(bucket, key, &id, number, last).await {
                                Ok(etag) => parts.push((number, etag)),
                                Err(e) => {
                                    let _ = client.abort_multipart_upload(bucket, key, &id).await;
                                    return Err(to_io(e));
                                }
                            }
                        }
                        match client
                            .complete_multipart_upload(bucket, key, &id, &parts)
                            .await
                        {
                            Ok(()) => Ok(()),
                            Err(e) => {
                                // If completion fails, leave no fragment (incomplete parts).
                                let _ = client.abort_multipart_upload(bucket, key, &id).await;
                                Err(to_io(e))
                            }
                        }
                    }
                };
            }
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
