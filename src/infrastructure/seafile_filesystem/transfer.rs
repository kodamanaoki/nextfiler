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
//!
//! # Stalls are watched here, not by `read_timeout` (#3185)
//!
//! reqwest's `read_timeout` is one fixed deadline before the response headers (it cuts an upload
//! that is still sending), and in a body it counts a consumer that stops pulling as silence (it
//! cuts a download into a slow destination). So the transfer client has none, and the upload fails
//! when its body is not pulled for the idle limit ([`ProgressClock`]). The time the body stream
//! spends waiting for the writer's data is not counted (a slow source is not a dead connection).

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{
    ProgressClock, fail_on_stall, spawn_streaming_download,
};
use crate::infrastructure::http_client::error_text;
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
use std::time::Duration;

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
    /// Marked as waiting while the writer has no data yet, and touched when a chunk (or the end)
    /// is handed out.
    clock: ProgressClock,
}

impl futures_core::Stream for ChunkStream {
    type Item = Result<Vec<u8>, io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Until data arrives, the body is waiting for the source, not for the network.
        self.clock.wait_for_source();
        let poll = self.rx.poll_recv(cx);
        if poll.is_ready() {
            self.clock.touch();
        }
        match poll {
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
    /// Shared with the body stream; touched when data is handed to the channel.
    clock: ProgressClock,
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
        Ok(Self::start_upload(
            request,
            size_hint,
            client.idle_timeout(),
            dir_inner.to_string(),
            name.to_string(),
            progress,
            cancel,
        ))
    }

    /// Starts the upload thread for a request that already points at the upload link and returns
    /// the writer.
    ///
    /// `idle` is how long the body may go unpulled (or the answer unreceived) before the upload
    /// fails.
    pub(crate) fn start_upload(
        request: RequestBuilder,
        size_hint: Option<u64>,
        idle: Duration,
        parent_dir: String,
        name: String,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        let context = format!("POST upload of {name}");

        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let finished = Arc::new(AtomicBool::new(false));
        let stream_finished = finished.clone();
        let clock = ProgressClock::new();
        let stream_clock = clock.clone();
        let file_name = name;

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
                    clock: stream_clock,
                },
                size_hint,
                parent_dir,
                file_name,
                context,
                idle,
            ));
            let _ = done_tx.send(outcome);
        });

        Self {
            tx: Some(tx),
            finished,
            done: done_rx,
            written: 0,
            progress,
            cancel,
            finalized: false,
            clock,
        }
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
    idle: Duration,
) -> io::Result<()> {
    // The stall watch reads the clock the body stream touches.
    let clock = stream.clock.clone();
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

    // No deadline derived from the length: the body is fed by the writer, so the time the request
    // takes includes the source's (a copy from a slow cloud). The stall watch is what ends a dead
    // connection, up to the response headers.
    let sent = fail_on_stall(request.multipart(form).send(), &clock, idle)
        .await
        // The body was not pulled (or the answer did not come) for the idle limit.
        .map_err(|_| server_timeout())?;
    let response = sent.map_err(|e| io::Error::other(format!("{context}: {}", error_text(&e))))?;
    let status = response.status();
    // The answer's body is bounded per piece by `idle` from here on, not by the clock of the
    // request's body: an answer that keeps arriving is read to its end, one that stops fails.
    let text = read_answer(response, idle, &context).await?;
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

/// Reads the answer's body as text, failing as [`server_timeout`] when no piece of it arrives for
/// `idle` (PR#3196 review).
///
/// A read error fails a successful answer: a `200` cut short after `[]` would otherwise pass the
/// JSON check with part of its body. On an error status the text read so far is returned, since
/// the status already decides the failure and the text only adds to its message.
async fn read_answer(
    mut response: reqwest::Response,
    idle: Duration,
    context: &str,
) -> io::Result<String> {
    let success = response.status().is_success();
    let mut bytes = Vec::new();
    loop {
        match tokio::time::timeout(idle, response.chunk()).await {
            Ok(Ok(Some(piece))) => bytes.extend_from_slice(&piece),
            Ok(Ok(None)) => break,
            Ok(Err(e)) if success => {
                return Err(io::Error::other(format!("{context}: {}", error_text(&e))));
            }
            Ok(Err(_)) => break,
            Err(_) => return Err(server_timeout()),
        }
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// No progress for the idle limit (#3185).
fn server_timeout() -> io::Error {
    ErrorDetail::key("error-detail-server-timeout").into_io(io::ErrorKind::TimedOut)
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
        // The data is ready from this moment, so the idle count starts here. If the network stops
        // and the stream is no longer pulled, the upload fails `idle` after this point.
        self.clock.touch();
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
