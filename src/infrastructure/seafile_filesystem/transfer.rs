//! Seafile's transfer streams (#2537). They bridge synchronous [`Read`] / [`Write`] and async HTTP.
//!
//! - **Download**: GETs the link obtained with `download_link` through [`spawn_streaming_download`],
//!   which is shared with the cloud FSs (the same as WebDAV / S3). A link **expires after being
//!   used once** (measurement), so it is not retried. **No Authorization is attached** to the link.
//! - **Upload**: POSTs `multipart/form-data` to the link obtained with `upload-link` (parent
//!   directory) (`?ret-json=1`, form fields `parent_dir`, `replace=1` and `file`). The body is
//!   fed as a bounded channel → stream so that the whole is not held in memory. It is sent with a
//!   length when the size is known, and with an unknown length (chunked; 200 in measurement) when
//!   not.
//!
//! # Not committed on `Drop` (it aborts)
//!
//! If the body of the stream is **closed normally**, the server treats what has arrived so far as
//! a completed upload and replaces the existing file (`replace=1`). However, on cancellation or a
//! read failure the common layer (`cross_fs_copy_items`) **drops the writer without calling
//! `flush()`**. Committing at that point would **break the destination with partial content or an
//! empty file** (the same trap as S3 #1080). So the body stream ends normally "only when it is
//! closed with the committed mark (`finished`) set", and when it is closed without the mark it
//! **ends with an error**. The HTTP side then drops the connection without completing the body, and
//! the server commits nothing (measurement: **a POST whose connection is cut midway does not break
//! the content of the existing file**). Committing the actual file is limited to an explicit
//! `flush()`.

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::seafile_filesystem::client::SeafileClient;
use crate::infrastructure::seafile_filesystem::error::to_io_error;
use reqwest::Method;
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll};

/// The number of chunks kept in flight per upload (the memory usage is about chunk size × 4).
const UPLOAD_CHANNEL_CAPACITY: usize = 4;

/// Obtains the download link and returns the body as a synchronous [`Read`].
///
/// A non-2xx is mapped to an error before the body is read (so that an error JSON is not mistaken
/// for the content). The check is finished before [`spawn_streaming_download`] returns, so a
/// failure surfaces here (#1864).
pub fn open_reader(
    client: &SeafileClient,
    repo_id: &str,
    inner: &str,
) -> Result<Box<dyn Read + Send>, AppError> {
    let link = block_on_async(client.download_link(repo_id, inner))??;
    let request = client.link_request(Method::GET, &link)?;
    let context = format!("GET download link of {inner}");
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

/// An adapter that maps the byte chunks of a bounded channel onto a body stream.
///
/// When the channel closes, it ends normally if `finished` is set and with an **error** if it is
/// not (see "Not committed on `Drop`" in the module doc).
struct ChunkStream {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    finished: Arc<AtomicBool>,
}

impl futures_core::Stream for ChunkStream {
    type Item = Result<Vec<u8>, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(None) => {
                if self.finished.load(Ordering::Acquire) {
                    Poll::Ready(None)
                } else {
                    Poll::Ready(Some(Err(ErrorDetail::with_diagnostic(
                        "error-detail-upload-interrupted",
                        "Seafile upload aborted before completion",
                    )
                    .into_io(io::ErrorKind::Other))))
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The writer for uploading to Seafile.
///
/// `write` sends chunks to a bounded channel (blocking when it is full to apply back pressure),
/// and `flush` completes the body and checks the server's response. **A server-side error becomes
/// known only at `flush`.**
pub struct SeafileWriter {
    /// Sends chunks to the upload thread. `None` means committed or already aborted.
    tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// The mark that says the body may be closed normally (only `flush` sets it).
    finished: Arc<AtomicBool>,
    /// The result of the upload completing (response already checked).
    done: mpsc::Receiver<io::Result<()>>,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
}

impl SeafileWriter {
    /// Obtains the upload-link of the parent directory, starts the upload thread and returns the
    /// writer.
    ///
    /// - `dir_inner`: the parent of the write destination (an absolute path inside the library).
    ///   The same value is used when obtaining the link and for `parent_dir` (a different one gives
    ///   403; measurement).
    /// - `name`: the file name of the write destination (a file of the same name is overwritten
    ///   with `replace=1`).
    /// - `size_hint`: if known, it is sent with a length.
    pub fn start(
        client: &SeafileClient,
        repo_id: &str,
        dir_inner: &str,
        name: &str,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let link = block_on_async(client.upload_link(repo_id, dir_inner))??;
        let url = if link.contains('?') {
            format!("{link}&ret-json=1")
        } else {
            format!("{link}?ret-json=1")
        };
        let request = client.link_request(Method::POST, &url)?;
        let context = format!("POST upload of {name}");

        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let finished = Arc::new(AtomicBool::new(false));
        let stream_finished = finished.clone();
        let parent_dir = dir_inner.to_string();
        let file_name = name.to_string();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(ErrorDetail::with_diagnostic(
                        "error-detail-client-start-failed",
                        format!("Tokio runtime for the Seafile upload: {e}"),
                    )
                    .into_io(io::ErrorKind::Other)));
                    return;
                }
            };
            let outcome = rt.block_on(upload(
                request,
                ChunkStream {
                    rx,
                    finished: stream_finished,
                },
                size_hint,
                parent_dir,
                file_name,
                context,
            ));
            let _ = done_tx.send(outcome);
        });

        Ok(Self {
            tx: Some(tx),
            finished,
            done: done_rx,
            written: 0,
            progress,
            cancel,
            finalized: false,
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// Completes the body and checks the server's response.
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        // Set the mark and then drop the sending end (in the reverse order the stream would read it
        // as "aborted").
        self.finished.store(true, Ordering::Release);
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            Err(_) => Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "the Seafile upload thread ended without reporting a result",
            )
            .into_io(io::ErrorKind::Other)),
        }
    }

    /// Discards an upload that is midway (on cancellation, or when dropped without `flush`).
    /// The sending end is dropped **without setting the mark**, so the body is not completed and the
    /// connection is cut.
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

/// The upload itself. It also checks the response (a 200 with a JSON array).
async fn upload(
    request: RequestBuilder,
    stream: ChunkStream,
    size_hint: Option<u64>,
    parent_dir: String,
    file_name: String,
    context: String,
) -> io::Result<()> {
    let body = reqwest::Body::wrap_stream(stream);
    let part = match size_hint {
        Some(len) => reqwest::multipart::Part::stream_with_length(body, len),
        None => reqwest::multipart::Part::stream(body),
    }
    .file_name(file_name)
    .mime_str("application/octet-stream")
    .map_err(io::Error::other)?;
    // Do not let the file name be converted to `%XX` (with the default conversion a Japanese name
    // would be saved garbled).
    let form = reqwest::multipart::Form::new()
        .percent_encode_noop()
        .text("parent_dir", parent_dir)
        .text("replace", "1")
        .part("file", part);

    let response = request
        .multipart(form)
        .send()
        .await
        .map_err(|e| io::Error::other(format!("{context}: {e}")))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(to_io_error(status, &text, &context));
    }
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Array(_)) => Ok(()),
        _ => Err(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("{context}: expected a JSON array"),
        )
        .into_io(io::ErrorKind::Other)),
    }
}

impl Write for SeafileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` is not used because `write_all` treats it as a signal to
            // retry, which loops forever (the same decision as the WebDAV / S3 writers).
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "Seafile upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other));
        };
        if buf.is_empty() {
            return Ok(0);
        }
        // If the bounded channel is full, block here and apply back pressure to match the upload
        // speed. The caller is a job worker thread, so blocking_send is fine.
        if tx.blocking_send(buf.to_vec()).is_err() {
            // The receiving side is gone, i.e. the upload has failed and ended. Take out the root
            // cause.
            self.finalized = true;
            self.tx.take();
            return Err(match self.done.recv() {
                Ok(Err(e)) => e,
                _ => ErrorDetail::with_diagnostic(
                    "error-detail-upload-interrupted",
                    "Seafile upload aborted",
                )
                .into_io(io::ErrorKind::Other),
            });
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // The common layer calls this after the transfer. Commit and propagate a server-side error.
        self.finalize()
    }
}

impl Drop for SeafileWriter {
    /// **Does not commit on Drop. It aborts** (see the module doc).
    fn drop(&mut self) {
        if !self.finalized {
            log::debug!("Seafile upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
