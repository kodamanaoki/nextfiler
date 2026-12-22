//! The primitive layer common to the cloud file systems.
//!
//! Gathers the common implementation of download streaming, REST response validation and
//! progress display names, which both the three simple REST services (Dropbox / Box / Google
//! Drive) and the Graph twins (OneDrive / SharePoint) build on. It is a behavior-preserving
//! internal dedup, and each file system plugs in only "building the download request" and
//! "response validation (its own error formatting)".

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::NameEquivalence;
use crate::infrastructure::http_client::error_text;
use std::future::Future;
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// A `Read` implementation that synchronously reads out the bytes supplied by a background
/// thread.
///
/// The download thread sends chunks into a bounded channel on its own runtime, and `read()`
/// blocks on the receiving side. As a result the caller (e.g. `cross_fs_copy_items`) feels the
/// real network latency between chunks and can report accurate progress.
pub struct CloudStreamingReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// The bytes of the latest chunk that have not been fully consumed yet.
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl CloudStreamingReader {
    fn new(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl Read for CloudStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            // First drain the pending chunk completely.
            if let Some(chunk) = &self.pending {
                let remaining = chunk.len() - self.pending_offset;
                if remaining > 0 {
                    let to_copy = remaining.min(buf.len());
                    buf[..to_copy].copy_from_slice(
                        &chunk[self.pending_offset..self.pending_offset + to_copy],
                    );
                    self.pending_offset += to_copy;
                    if self.pending_offset >= chunk.len() {
                        self.pending = None;
                        self.pending_offset = 0;
                    }
                    return Ok(to_copy);
                }
            }
            // Receive the next chunk from the download thread.
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // channel closed = EOF
            }
        }
    }
}

/// Runs the download on a dedicated thread (plus a single-thread runtime it owns) and returns a
/// `CloudStreamingReader`.
///
/// **It waits until the response headers have been checked before returning** (#1864). The
/// delivery of the body is in the background as before; all that is waited for is the result of
/// `send()` and `check`. If it stayed deferred, `open_read` would look successful even for an
/// unreadable item and the failure would not surface until the first `read()` —
/// `cross_fs_copy_items` finishes `open_write` in the meantime, so **a 0-byte container is left
/// at the destination although not a single byte could be carried**. The same goes for D&D to
/// the outside (`IDataObject::GetData`): it fails after the chance to return `E_FAIL` has passed.
///
/// The wait does not grow. Every caller starts reading right after opening, so the wait for the
/// headers merely moves from `read()` to `open_read`. What shifts is one round trip of "the
/// overlap of sending the request and `open_write`"; if the destination is local, `open_write` is
/// `File::create`, so it is practically zero, and the overlap matters only for cloud-to-cloud
/// streaming transfers.
///
/// # Arguments
/// - `request`: a `reqwest::RequestBuilder` with the URL, method, authentication and headers
///   already built. It is moved into the thread and `send()` is called.
/// - `check`: response validation. On success it returns the original response as is; on failure
///   it returns the error specific to each cloud.
///
/// The error type is accepted as `E: Into<AppError>` so that **only the file system that can
/// translate does the translating**. The ones that build an `io::Error` (S3 / WebDAV / Graph)
/// fall into `AppError::Io` automatically, and the ones that hold an `AppError` (the three simple
/// REST services) keep the kind — if `io::Error::other(e.to_string())` were put in between,
/// [`AppError::Unsupported`], for example, would turn into `AppError::Io("Unsupported operation")`,
/// and the display would become `error-io`'s "I/O error occurred: …".
pub fn spawn_streaming_download<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
) -> Result<Box<dyn Read + Send>, AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    spawn_streaming_download_sized(request, check).map(|(reader, _)| reader)
}

/// A version of [`spawn_streaming_download`] that adds **the body length the response claimed**
/// (`Content-Length`) (#1874).
///
/// The length is needed only when **the metadata of the listing does not represent the amount of
/// the body**. For Google Drive's native formats, the `size` returned by `files.list` and the
/// actual number of bytes of `export` differ by orders of magnitude (measurement 2026-08-26:
/// 3,032,344 against 25,403), so using the listed value as the denominator of progress or as the
/// size hint of an upload makes the progress peg out immediately, and if the destination is a
/// cloud, a `Content-Range` is built with the wrong total.
///
/// **This value always matches the number of bytes of the body.** `reqwest` has no `gzip` /
/// `brotli` / `deflate` in its dependency features (`Cargo.toml`), so no transparent decompression
/// happens, and if `Content-Length` is present it is exactly the number of bytes that will be
/// received. Conversely, if the server replied with chunked transfer, **the header itself is
/// absent**, so it is `None` — in that case, do not guess; convey "total unknown".
///
/// It is read from the response **after** it has passed the check (`check`), so that the body of
/// a 403 is not picked up as a length.
pub fn spawn_streaming_download_sized<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    spawn_streaming_download_sized_with_idle(
        request,
        check,
        crate::infrastructure::http_client::CLOUD_IDLE_TIMEOUT,
    )
}

/// [`spawn_streaming_download_sized`] with the idle limit given (tests shorten it) (#3184).
///
/// The limit is applied here, per wait on the network — for the response headers and for each
/// piece of the body — rather than by the HTTP client's `read_timeout`. reqwest counts the time
/// from handing out one piece to the next poll as silence, so a consumer that blocks (a slow
/// destination write) for longer than the limit would fail a download that is still receiving.
/// Here the clock runs only while this thread waits for the network.
pub(crate) fn spawn_streaming_download_sized_with_idle<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
    idle: std::time::Duration,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    let (ready_rx, rx) = start_streaming_download(request, check, idle, None);
    // The handshake fails to arrive only when the download thread died before sending (a failure
    // to build the runtime sends `Err`). Do not silently turn it into success.
    match ready_rx.recv() {
        Ok(ready) => ready.map(|len| streaming_reader(rx, len)),
        Err(_) => Err(handshake_lost()),
    }
}

/// [`spawn_streaming_download_sized`] whose wait for the response headers **can be given up**
/// (#3079 / PR#3189 review).
///
/// The idle limit of #3184 ends a connection that stays silent, but a caller that is cancelled
/// — or whose own deadline runs out — must not wait for that limit. Here the caller waits in
/// `tick` slices and asks `stop` between them; when it answers `Some`, the download thread is
/// told to drop the request (which closes the connection) and that error is returned. Once the
/// headers are handed over, the body streams as with [`spawn_streaming_download_sized`], under
/// the same idle limit.
pub fn spawn_streaming_download_sized_until<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
    tick: Duration,
    stop: &dyn Fn() -> Option<AppError>,
) -> Result<(Box<dyn Read + Send>, Option<u64>), AppError>
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    let abandon = Arc::new(tokio::sync::Notify::new());
    let (ready_rx, rx) = start_streaming_download(
        request,
        check,
        crate::infrastructure::http_client::CLOUD_IDLE_TIMEOUT,
        Some(abandon.clone()),
    );
    loop {
        match ready_rx.recv_timeout(tick) {
            Ok(ready) => return ready.map(|len| streaming_reader(rx, len)),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(e) = stop() {
                    // A stored permit: the thread drops the request even if it has not reached
                    // the `select!` yet.
                    abandon.notify_one();
                    return Err(e);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(handshake_lost()),
        }
    }
}

fn streaming_reader(
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    len: Option<u64>,
) -> (Box<dyn Read + Send>, Option<u64>) {
    (Box::new(CloudStreamingReader::new(rx)), len)
}

fn handshake_lost() -> AppError {
    AppError::Io(
        ErrorDetail::with_diagnostic(
            "error-detail-download-failed",
            "cloud download thread ended before the response was checked",
        )
        .into_io(io::ErrorKind::Other),
    )
}

/// No response within the idle limit (#3184).
fn server_timeout() -> AppError {
    AppError::Io(ErrorDetail::key("error-detail-server-timeout").into_io(io::ErrorKind::TimedOut))
}

/// The download thread shared by the `spawn_streaming_download_sized*` functions: returns the
/// handshake (the checked headers' `Content-Length`, or the error) and the body channel.
///
/// Every wait on the network — the headers, the response check and each piece of the body — is
/// bounded by `idle` (#3184). With `abandon`, those waits also race a give-up notification; a
/// notified thread drops the request and its connection (#3079).
#[allow(clippy::type_complexity)]
fn start_streaming_download<C, Fut, E>(
    request: reqwest::RequestBuilder,
    check: C,
    idle: Duration,
    abandon: Option<Arc<tokio::sync::Notify>>,
) -> (
    mpsc::Receiver<Result<Option<u64>, AppError>>,
    mpsc::Receiver<io::Result<Vec<u8>>>,
)
where
    C: FnOnce(reqwest::Response) -> Fut + Send + 'static,
    Fut: Future<Output = Result<reqwest::Response, E>>,
    E: Into<AppError>,
{
    // Bounded channel: keep at most 4 chunks in flight, which holds down memory use while
    // keeping the downloader one step ahead of the writer.
    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    // A one-slot handshake that returns the result of checking the response headers (#1864).
    // Keep it separate from the body channel — putting it on the same channel would return to
    // the form where "the error surfaces at the first `read()`".
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<Option<u64>, AppError>>(1);

    std::thread::spawn(move || {
        // Each thread has its own single-thread runtime, so there is no need to care whether an
        // existing runtime is active.
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = ready_tx.send(Err(AppError::Io(
                    ErrorDetail::with_diagnostic(
                        "error-detail-client-start-failed",
                        format!("Tokio runtime for cloud download: {}", e),
                    )
                    .into_io(io::ErrorKind::Other),
                )));
                return;
            }
        };

        rt.block_on(async move {
            let headers = async move {
                let sent = match tokio::time::timeout(idle, request.send()).await {
                    Ok(sent) => sent,
                    // No response headers within the idle limit.
                    Err(_) => return Err(server_timeout()),
                };
                // `check` may read the body (an error response's message), and the client has
                // no read timeout, so that read is bounded here too.
                match sent {
                    Ok(r) => match tokio::time::timeout(idle, check(r)).await {
                        Ok(checked) => checked.map_err(Into::into),
                        Err(_) => Err(server_timeout()),
                    },
                    Err(e) => Err(AppError::Io(io::Error::other(error_text(&e)))),
                }
            };
            let checked = match &abandon {
                Some(abandon) => tokio::select! {
                    checked = headers => checked,
                    // The caller gave up: dropping `headers` drops the request and its
                    // connection.
                    _ = abandon.notified() => return,
                },
                None => headers.await,
            };
            let mut response = match checked {
                Ok(r) => r,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            // Failures from here on happen in the middle of the body, so they are passed to the
            // `read()` side.
            if ready_tx.send(Ok(response.content_length())).is_err() {
                return; // The caller has already given up.
            }
            drop(ready_tx);

            // Stream the response body in network-sized chunks. `chunk()` does not need
            // reqwest's `stream` feature.
            //
            // **The give-up notice is still watched here** (PR#3189 review P2): the caller may
            // decide to give up in the same instant the handshake above succeeds, and then never
            // takes the reader. Without this, a body whose first chunk never comes would keep this
            // thread and its connection until the idle limit, since a dropped reader is noticed
            // only at the next send. After a successful hand-over the caller never notifies, so
            // this never cuts a body the reader is consuming.
            loop {
                let next = tokio::time::timeout(idle, response.chunk());
                let waited = match &abandon {
                    Some(abandon) => tokio::select! {
                        waited = next => waited,
                        _ = abandon.notified() => break,
                    },
                    None => next.await,
                };
                let chunk = match waited {
                    Ok(chunk) => chunk,
                    Err(_) => {
                        // The body stopped arriving for the idle limit.
                        let _ = tx.send(Err(ErrorDetail::key("error-detail-server-timeout")
                            .into_io(io::ErrorKind::TimedOut)));
                        break;
                    }
                };
                match chunk {
                    Ok(Some(bytes)) => {
                        if tx.send(Ok(bytes.to_vec())).is_err() {
                            break; // The reader was dropped = early abort.
                        }
                    }
                    Ok(None) => break, // EOF
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(error_text(&e))));
                        break;
                    }
                }
            }
            // Here `tx` is dropped and the channel closes, telling the reader about EOF.
        });
    });
    (ready_rx, rx)
}

/// HTTP response validation common to the three simple REST services (Dropbox / Box / Google
/// Drive).
///
/// On success it returns the original response as is (so a following `.json()` etc. is possible),
/// and a 401 falls into `AppError::Unauthorized`. For any other error it passes the response and
/// the status to `on_error` and has it formatted into each provider's own message (including the
/// differences in separators and body-reading fallbacks).
///
/// # Arguments
/// - `response`: the HTTP response returned by `reqwest::Client`
/// - `on_error`: a closure that builds the `AppError` for a non-401 error
pub async fn check_rest_response<F, Fut>(
    response: reqwest::Response,
    on_error: F,
) -> Result<reqwest::Response, AppError>
where
    F: FnOnce(reqwest::Response, reqwest::StatusCode) -> Fut,
    Fut: Future<Output = AppError>,
{
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status.as_u16() == 401 {
        return Err(AppError::Unauthorized);
    }
    Err(on_error(response, status).await)
}

/// A shared clock of "when did the transfer last make progress" (#3184).
///
/// An upload sent as one request has no per-piece answer from the server, so the only sign of a
/// stalled connection is that the body stops being pulled. The body stream calls [`touch`]
/// (Self::touch) whenever it hands out a piece, and [`fail_on_stall`] watches the clock.
///
/// A body fed by a writer (WebDAV / Seafile) is also not pulled while it waits for the **source**
/// to supply more data, which is not a sign of a dead connection: a slow source (a copy from a
/// slow cloud) must not be cut off. The body stream calls [`wait_for_source`]
/// (Self::wait_for_source) before it polls for data, and the clock does not count the time until
/// the next [`touch`](Self::touch) (the writer touches it when it hands data over, so the count
/// starts afresh from that moment).
#[derive(Clone)]
pub(crate) struct ProgressClock {
    base: Instant,
    /// Milliseconds since `base` of the last progress.
    last_ms: Arc<AtomicU64>,
    /// Whether the body stream is waiting for the source's data (not counted as a stall).
    waiting_for_source: Arc<AtomicBool>,
}

impl ProgressClock {
    /// Starts the clock; the creation counts as progress.
    pub(crate) fn new() -> Self {
        Self {
            base: Instant::now(),
            last_ms: Arc::new(AtomicU64::new(0)),
            waiting_for_source: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Records that the transfer made progress just now. It also ends a wait for the source, and
    /// the count restarts from this moment.
    pub(crate) fn touch(&self) {
        // The time is stored before the flag is lowered (`Release`, read with `Acquire`), so a
        // reader that sees the flag down also sees the new time: lowered first, a reader between
        // the two stores would measure from the time before the wait and report a false stall.
        self.last_ms
            .store(self.base.elapsed().as_millis() as u64, Ordering::Relaxed);
        self.waiting_for_source.store(false, Ordering::Release);
    }

    /// Records that the body stream is waiting for the source's data. The wait is not counted as
    /// a stall until the next [`touch`](Self::touch).
    pub(crate) fn wait_for_source(&self) {
        self.waiting_for_source.store(true, Ordering::Release);
    }

    /// The time since the last progress; zero while waiting for the source.
    fn since_last(&self) -> Duration {
        if self.waiting_for_source.load(Ordering::Acquire) {
            return Duration::ZERO;
        }
        let last = Duration::from_millis(self.last_ms.load(Ordering::Relaxed));
        self.base.elapsed().saturating_sub(last)
    }
}

/// [`fail_on_stall`] ran out of patience: the clock did not advance for the idle limit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StallTimedOut;

/// Runs `fut`, failing with [`StallTimedOut`] once `clock` has not advanced for `idle`.
///
/// Unlike `tokio::time::timeout`, the deadline moves whenever the clock is touched, so a
/// transfer that keeps making progress may run for any length of time, while one that stops is
/// cut off after `idle`. A wait on the server's answer after the last piece is counted by the
/// same clock, from that last piece. A wait for the source
/// ([`ProgressClock::wait_for_source`]) is not counted at all, so a source that never supplies
/// more data is bounded by the source's own limits, not here. pCloud also keeps an overall cap
/// derived from the length; WebDAV and Seafile do not (their body includes the source's time).
pub(crate) async fn fail_on_stall<F: Future>(
    fut: F,
    clock: &ProgressClock,
    idle: Duration,
) -> Result<F::Output, StallTimedOut> {
    tokio::pin!(fut);
    loop {
        let remaining = idle.saturating_sub(clock.since_last());
        if remaining.is_zero() {
            return Err(StallTimedOut);
        }
        tokio::select! {
            out = &mut fut => return Ok(out),
            _ = tokio::time::sleep(remaining) => {}
        }
    }
}

/// Returns the display name for the progress dialog. It uses `names[i]` if present, otherwise
/// `fallback` (normally the item_id).
///
/// Box / Google Drive cannot restore the real name from a `{scheme}://{id}` path, so the real
/// name that the caller passed around takes priority (#467).
pub fn display_name_at(names: Option<&[String]>, i: usize, fallback: &str) -> String {
    names
        .and_then(|n| n.get(i))
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

/// Turns the path of the containing folder into a display path relative to the search origin
/// (#1301 / #1303). If it is directly under the origin, an empty string (the "Location" column
/// is blank).
///
/// Server-side search returns results from arbitrary depths, so unlike a traversal it has no
/// "road we came down". Instead, the origin part is stripped from the location the service
/// returns (Graph's item_path, Dropbox's `path_display`) to make it relative. The separator is
/// assumed to be `/` (the cloud notation).
///
/// **Match per segment.** With a string `strip_prefix`, the origin `Work` would also prefix-match
/// `Workshop`, and the location of another folder would come out as a nonexistent hierarchy
/// `hop/...`. An implementation that cuts at byte positions also risks splitting a UTF-8 boundary
/// with non-ASCII names.
///
/// **Leave the matching to `equivalence`.** The origin comes from user input or a saved path, and
/// the location comes from the service's canonical / display notation, so **the case can differ
/// even for the same folder**. OneDrive / SharePoint / Dropbox are
/// [`NameEquivalence::IgnoreCase`], so for the origin `/work` a response of `/Work/Sub` is the
/// same place — comparing case-sensitively here fails to make it relative, and the location
/// becomes `Work/Sub` instead of `Sub`, and for a direct child `Work` instead of blank.
///
/// **Cut the display out of the original `parent`.** Showing the key folded for comparison as is
/// would make the notation the user sees in the breadcrumb and the notation in the column
/// disagree.
///
/// A location outside the origin is returned as is, uncut. It cannot be made relative to the
/// base, but "where it is" is conveyed correctly (an empty string would make it
/// indistinguishable from directly under the origin).
pub fn relative_location(base: &str, parent: &str, equivalence: NameEquivalence) -> String {
    let base_segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    let parent_segs: Vec<&str> = parent.split('/').filter(|s| !s.is_empty()).collect();
    if base_segs.is_empty() {
        return parent_segs.join("/");
    }
    let under_base = parent_segs.len() >= base_segs.len()
        && base_segs
            .iter()
            .zip(&parent_segs)
            .all(|(b, p)| equivalence.name_key(b) == equivalence.name_key(p));
    if under_base {
        parent_segs[base_segs.len()..].join("/")
    } else {
        parent_segs.join("/")
    }
}
