//! Transfer streams for WebDAV (#870). They bridge synchronous [`Read`] / [`Write`] and
//! asynchronous HTTP.
//!
//! The `FileSystem` contract is synchronous but reqwest is asynchronous, so a transfer runs on a
//! **dedicated thread with a single-threaded runtime** and exchanges bytes over a bounded channel
//! (which applies backpressure while keeping memory use down).
//!
//! - **Download (GET)**: reuses [`spawn_streaming_download`], shared with the cloud file systems.
//! - **Upload (PUT)**: plain WebDAV has no chunked-upload session (Nextcloud's own extension is
//!   out of scope), so the whole body is sent in one `PUT`. To avoid holding the whole body in
//!   memory, the synchronous `write` sends into a bounded channel, and the upload thread consumes
//!   it as a [`reqwest::Body::wrap_stream`] stream.
//!
//! **Stalls are watched here, not by `read_timeout`** (#3185). reqwest's `read_timeout` is one
//! fixed deadline before the response headers (it cuts an upload that is still sending), and in a
//! body it counts a consumer that stops pulling as silence (it cuts a download into a slow
//! destination). So the transfer client has none, and the upload fails when its body is not pulled
//! for the idle limit ([`ProgressClock`]). The time the body stream spends waiting for the writer's
//! data is not counted (a slow source is not a dead connection).

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::cloud_primitives::{
    ProgressClock, fail_on_stall, spawn_streaming_download,
};
use crate::infrastructure::webdav_filesystem::error::{location_header, status_to_io_error};
use reqwest::RequestBuilder;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::task::{Context, Poll};
use std::time::Duration;

/// The number of chunks kept in flight per upload. It keeps the writer slightly ahead of the
/// reader while holding memory use to about "chunk size × 4".
const UPLOAD_CHANNEL_CAPACITY: usize = 4;

/// Returns the response body of a `GET` as a synchronous [`Read`].
///
/// A non-2xx is mapped to an error before the body is read (so that an HTML error page is not
/// taken as the contents). A 3xx is likewise treated as a failure (redirects are not followed
/// automatically, and since the target is a file, completing a trailing `/` does not help either,
/// so it is surfaced with the `Location` attached).
pub(crate) fn open_read(
    request: RequestBuilder,
    context: String,
) -> Result<Box<dyn Read + Send>, AppError> {
    spawn_streaming_download(request, move |response| async move {
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else {
            Err(status_to_io_error(
                status,
                location_header(&response),
                &context,
            ))
        }
    })
}

/// A stream for handing the bytes of a bounded channel to [`reqwest::Body::wrap_stream`].
///
/// A thin adapter that maps `tokio`'s `Receiver::poll_recv` straight onto
/// [`futures_core::Stream`].
struct ChunkStream {
    rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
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
        poll.map(|chunk| chunk.map(Ok))
    }
}

/// The writer for `PUT` uploads.
///
/// `write` sends chunks into the bounded channel (blocking when it is full, which applies
/// backpressure), and `flush` (which the common layer always calls after the transfer) closes the
/// channel, waits for the server's response and checks the status. **A server-side error is only
/// known at this point**, so it is always propagated by `flush` (the same design as FTP's
/// `FtpWriter`).
pub(crate) struct WebDavWriter {
    /// Sends chunks to the upload thread. `None` means finalized (EOF has been sent).
    tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// Receives the result of the completed upload (status already checked).
    done: mpsc::Receiver<io::Result<()>>,
    /// The cumulative number of bytes sent so far (for the progress callback).
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    finalized: bool,
    /// Shared with the body stream; touched when data is handed to the channel.
    clock: ProgressClock,
}

impl WebDavWriter {
    /// Starts the `PUT` request on the upload thread and returns a writer that writes into it.
    ///
    /// If `size_hint` is known, `Content-Length` is set explicitly. The default for a streaming
    /// body is chunked transfer-encoding, but some WebDAV servers (some NAS devices, old IIS) do
    /// not accept it, so when the size is known the body is sent with a content-length to favor
    /// compatibility.
    ///
    /// `idle` is how long the body may go unpulled (or the answer unreceived) before the upload
    /// fails.
    pub(crate) fn start(
        request: RequestBuilder,
        size_hint: Option<u64>,
        idle: Duration,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        context: String,
    ) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let clock = ProgressClock::new();
        let stream_clock = clock.clone();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(ErrorDetail::with_diagnostic(
                        "error-detail-client-start-failed",
                        format!("Tokio runtime for the WebDAV upload: {e}"),
                    )
                    .into_io(io::ErrorKind::Other)));
                    return;
                }
            };
            rt.block_on(async move {
                let body = reqwest::Body::wrap_stream(ChunkStream {
                    rx,
                    clock: stream_clock.clone(),
                });
                let request = match size_hint {
                    // No deadline derived from the length: the body is fed by the writer, so the
                    // time the request takes includes the source's (a copy from a slow cloud). The
                    // stall watch below is what ends a dead connection.
                    Some(len) => request.header(reqwest::header::CONTENT_LENGTH, len),
                    None => request,
                };
                let exchange = async {
                    match request.body(body).send().await {
                        Ok(response) => {
                            let status = response.status();
                            if status.is_success() {
                                Ok(())
                            } else {
                                Err(status_to_io_error(
                                    status,
                                    location_header(&response),
                                    &context,
                                ))
                            }
                        }
                        Err(e) => Err(io::Error::other(format!("{context}: {e}"))),
                    }
                };
                let outcome = match fail_on_stall(exchange, &stream_clock, idle).await {
                    Ok(outcome) => outcome,
                    // The body was not pulled (or the answer did not come) for the idle limit.
                    Err(_) => Err(ErrorDetail::key("error-detail-server-timeout")
                        .into_io(io::ErrorKind::TimedOut)),
                };
                let _ = done_tx.send(outcome);
            });
        });

        Self {
            tx: Some(tx),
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

    /// Closes the channel, finalizes the upload and checks the server's response.
    fn finalize(&mut self) -> io::Result<()> {
        if self.finalized {
            return Ok(());
        }
        self.finalized = true;
        // Dropping the sending end makes the stream reach EOF, which completes the request body.
        self.tx.take();
        match self.done.recv() {
            Ok(result) => result,
            // The upload thread ended without returning a result (a panic, etc.).
            Err(_) => Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "WebDAV upload thread ended without reporting a result",
            )
            .into_io(io::ErrorKind::Other)),
        }
    }

    /// Discards an upload in progress (on cancellation). Dropping the sending end aborts the
    /// request.
    fn abort(&mut self) {
        self.finalized = true;
        self.tx.take();
    }
}

impl Write for WebDavWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` is not used, because `write_all` treats it as a signal to
            // retry and loops forever (the same decision as the FTP writer).
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        let Some(tx) = self.tx.as_ref() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "WebDAV upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other));
        };
        if buf.is_empty() {
            return Ok(0);
        }
        // The data is ready from this moment, so the idle count starts here. If the network
        // stops and the stream is no longer pulled, the upload fails `idle` after this point.
        self.clock.touch();
        // If the bounded channel is full, block here and apply backpressure matching the upload
        // speed. The caller is a job worker thread, not on the runtime, so blocking_send is fine.
        if tx.blocking_send(buf.to_vec()).is_err() {
            // The receiving side is gone, i.e. the upload failed and ended. The finalization
            // takes out the real cause.
            self.finalized = true;
            self.tx.take();
            return Err(match self.done.recv() {
                Ok(Err(e)) => e,
                _ => ErrorDetail::with_diagnostic(
                    "error-detail-upload-interrupted",
                    "WebDAV upload aborted",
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
        // The common layer calls this after the transfer. Finalize and propagate a server-side
        // error.
        self.finalize()
    }
}

impl Drop for WebDavWriter {
    fn drop(&mut self) {
        if !self.finalized {
            // Dropped without a flush (a safety net). An error cannot be propagated from Drop, so
            // it is at least logged to keep it observable (normally the common layer has already
            // flushed and this is a no-op).
            if let Err(e) = self.finalize() {
                log::warn!("WebDAV upload finalize on drop failed: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A constructor for verifying only the writer's state transitions without waking the upload
    /// thread. (`start` needs a real request, so the channels are assembled directly here.)
    fn writer_with_channels() -> (
        WebDavWriter,
        tokio::sync::mpsc::Receiver<Vec<u8>>,
        mpsc::Sender<io::Result<()>>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<()>>();
        let writer = WebDavWriter {
            tx: Some(tx),
            done: done_rx,
            written: 0,
            progress: None,
            cancel: None,
            finalized: false,
            clock: ProgressClock::new(),
        };
        (writer, rx, done_tx)
    }

    #[test]
    fn test_write_sends_chunks_and_reports_progress() {
        let (mut writer, mut rx, done_tx) = writer_with_channels();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        writer.progress = Some(Arc::new(move |n| sink.lock().unwrap().push(n)));

        assert_eq!(writer.write(b"hello").unwrap(), 5);
        assert_eq!(writer.write(b" world").unwrap(), 6);
        assert_eq!(rx.blocking_recv().as_deref(), Some(&b"hello"[..]));
        assert_eq!(rx.blocking_recv().as_deref(), Some(&b" world"[..]));
        // Progress is reported as the cumulative number of bytes.
        assert_eq!(*seen.lock().unwrap(), vec![5, 11]);

        // flush closes the channel and propagates the upload result.
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        assert!(
            rx.blocking_recv().is_none(),
            "the sending end is dropped and EOF is reached"
        );
    }

    #[test]
    fn test_flush_propagates_server_error() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx
            .send(Err(io::Error::other("PUT /a: HTTP 507")))
            .unwrap();
        let err = writer
            .flush()
            .expect_err("a server error surfaces at flush");
        assert!(err.to_string().contains("507"), "got {err}");
    }

    #[test]
    fn test_flush_is_idempotent() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        // The second one is already finalized, so it does nothing and succeeds (so does a
        // re-finalization from drop).
        writer.flush().unwrap();
    }

    #[test]
    fn test_write_after_finalize_errors() {
        let (mut writer, _rx, done_tx) = writer_with_channels();
        done_tx.send(Ok(())).unwrap();
        writer.flush().unwrap();
        let err = writer
            .write(b"x")
            .expect_err("a write after finalization fails");
        assert!(err.to_string().contains("already finalized"), "got {err}");
    }

    #[test]
    fn test_cancel_aborts_without_interrupted_kind() {
        let (mut writer, _rx, _done_tx) = writer_with_channels();
        let cancel = Arc::new(AtomicBool::new(true));
        writer.cancel = Some(cancel);
        let err = writer
            .write(b"x")
            .expect_err("an abort error on cancellation");
        // Interrupted, which makes `write_all` retry, is not used.
        assert_ne!(err.kind(), io::ErrorKind::Interrupted);
        assert!(err.to_string().contains("cancelled"), "got {err}");
    }

    #[test]
    fn test_empty_write_is_noop() {
        let (mut writer, _rx, _done_tx) = writer_with_channels();
        assert_eq!(writer.write(b"").unwrap(), 0);
        assert_eq!(writer.written, 0);
    }

    // ─── Surfacing redirects (#962) ──────────────────────────────────────
    //
    // A trailing-`/` retry does not work for GET / PUT because the target is a file. The wiring
    // that makes a 3xx fail as it is and surfaces it with the `Location` attached is pinned with a
    // mock server. The transfer runs on its own thread and runtime, so the tests are written
    // synchronously (not `#[tokio::test]`).

    use crate::infrastructure::webdav_filesystem::test_support::mock_client;

    #[test]
    fn test_download_surfaces_redirect_with_location() {
        let mut server = mockito::Server::new();
        let _redirected = server
            .mock("GET", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .create();

        let client = mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        let err = open_read(
            client
                .authorized_request(reqwest::Method::GET, &url)
                .unwrap(),
            "GET /dav/a.txt".to_string(),
        )
        .err()
        .expect("a 3xx fails without letting the body be read");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    #[test]
    fn test_upload_surfaces_redirect_with_location() {
        let mut server = mockito::Server::new();
        let _redirected = server
            .mock("PUT", "/dav/a.txt")
            .with_status(301)
            .with_header("Location", "https://nas.local/dav/a.txt")
            .create();

        let client = mock_client(&server);
        let url = client.url_for("/dav/a.txt", false);
        let mut writer = WebDavWriter::start(
            client
                .authorized_request(reqwest::Method::PUT, &url)
                .unwrap(),
            Some(5),
            Duration::from_secs(60),
            None,
            None,
            "PUT /dav/a.txt".to_string(),
        );

        // A server-side error is only known at flush (finalization).
        let _ = writer.write(b"hello");
        let err = writer
            .flush()
            .expect_err("a 3xx is propagated at finalization");
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    // ─── Timeouts of the transfers (#3185) ──────────────────────────────────
    //
    // Every client is built with connect = 5 s and idle (`read_timeout`) = 1 s against a loopback
    // server.

    use crate::infrastructure::cert_tofu::{CertMode, TrustedCertsStore};
    use crate::infrastructure::http_client::test_servers::Reply;
    use crate::infrastructure::rest_cloud_test_support::{finish_within_guard, serve_blocking};
    use crate::infrastructure::webdav_filesystem::client::WebDavClient;

    const IDLE: Duration = Duration::from_secs(1);

    /// A plain-text client against the loopback endpoint at `base` (`http://host:port`).
    fn timeout_client(base: &str) -> WebDavClient {
        let url = url::Url::parse(base).unwrap();
        let dir = tempfile::tempdir().unwrap();
        WebDavClient::new(
            url.host_str().unwrap(),
            url.port().unwrap(),
            false,
            "alice",
            Some("secret"),
            Arc::new(TrustedCertsStore::with_path(
                dir.path().join("trusted_certs.json"),
            )),
            Duration::from_secs(5),
            IDLE,
            CertMode::Strict,
        )
        .unwrap()
    }

    fn created() -> Reply {
        Reply::After {
            delay: Duration::ZERO,
            status: 201,
            body: String::new(),
        }
    }

    fn timeout_writer(base: &str, len: u64) -> WebDavWriter {
        let client = timeout_client(base);
        let url = client.url_for("/a.txt", false);
        WebDavWriter::start(
            client
                .authorized_request(reqwest::Method::PUT, &url)
                .unwrap(),
            Some(len),
            client.idle_timeout(),
            None,
            None,
            "PUT /a.txt".to_string(),
        )
    }

    /// An upload that keeps sending for longer than the idle limit is not cut: before, the
    /// client's `read_timeout` was a fixed deadline from the start of the send.
    #[test]
    fn webdav_upload_keeps_sending_past_the_idle_timeout() {
        let (_rt, url) = serve_blocking(created());
        let chunk = vec![7u8; 4096];
        let (result, _) = finish_within_guard(move || {
            let mut writer = timeout_writer(&url, 6 * 4096);
            for _ in 0..6 {
                writer.write_all(&chunk)?;
                std::thread::sleep(Duration::from_millis(400));
            }
            writer.flush()
        });
        result.expect("an upload that keeps sending should not be cut");
    }

    /// A source that pauses longer than the idle limit does not fail the upload: the wait for the
    /// writer's data is not counted as a stall.
    #[test]
    fn webdav_upload_waits_for_a_slow_source() {
        let (_rt, url) = serve_blocking(created());
        let chunk = vec![7u8; 8192];
        let (result, _) = finish_within_guard(move || {
            let mut writer = timeout_writer(&url, 2 * 8192);
            writer.write_all(&chunk)?;
            std::thread::sleep(Duration::from_millis(1500));
            writer.write_all(&chunk)?;
            writer.flush()
        });
        result.expect("a slow source should be waited for");
    }

    /// A server that never answers fails the upload as `TimedOut` by the idle limit.
    #[test]
    fn webdav_upload_fails_when_the_server_stops_answering() {
        let (_rt, url) = serve_blocking(Reply::Silent);
        let (result, elapsed) = finish_within_guard(move || {
            let mut writer = timeout_writer(&url, 5);
            writer.write_all(b"hello")?;
            writer.flush()
        });
        let err = result.expect_err("a silent server should fail the upload");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "got {err}");
        assert!(
            elapsed < Duration::from_secs(5),
            "it should end by the idle limit, took {elapsed:?}"
        );
    }

    /// A connection that stops taking the body fails the upload by the idle limit: once the
    /// socket buffers are full the body is no longer pulled, and the writer's last hand-over
    /// starts the count. The body is far larger than the buffers, so the stall comes in the middle
    /// of the body rather than in the wait for the answer.
    #[test]
    fn webdav_upload_fails_when_the_connection_stops_taking_the_body() {
        const TOTAL: usize = 32 * 1024 * 1024;
        let (_rt, url) = serve_blocking(Reply::Deaf);
        let (result, elapsed) = finish_within_guard(move || {
            let chunk = vec![7u8; 64 * 1024];
            let mut writer = timeout_writer(&url, TOTAL as u64);
            let mut sent = 0;
            for _ in 0..TOTAL / chunk.len() {
                if let Err(e) = writer.write_all(&chunk) {
                    return (sent, Err(e));
                }
                sent += chunk.len();
            }
            (sent, writer.flush())
        });
        let (sent, result) = result;
        assert!(
            sent < TOTAL,
            "the stall should come in the middle of the body, all {sent} bytes were taken"
        );
        let err = result.expect_err("a connection that takes no data should fail the upload");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "got {err}");
        assert!(
            elapsed < Duration::from_secs(5),
            "it should end by the idle limit, took {elapsed:?}"
        );
    }

    /// A consumer that pauses longer than the idle limit does not cut the download: the transfer
    /// client has no `read_timeout` (which counts the consumer's pause as silence).
    #[test]
    fn webdav_download_survives_a_slow_consumer() {
        let (_rt, url) = serve_blocking(Reply::Trickle {
            len: 20,
            every: Duration::from_millis(20),
        });
        let (result, _) = finish_within_guard(move || {
            let client = timeout_client(&url);
            let target = client.url_for("/a.txt", false);
            let mut reader = open_read(
                client
                    .authorized_request(reqwest::Method::GET, &target)
                    .map_err(|e| e.to_string())?,
                "GET /a.txt".to_string(),
            )
            .map_err(|e| e.to_string())?;
            let mut first = [0u8; 1];
            reader.read_exact(&mut first).map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(1500));
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).map_err(|e| e.to_string())?;
            Ok::<usize, String>(1 + rest.len())
        });
        assert_eq!(result.expect("the slow consumer should be waited for"), 20);
    }
}
