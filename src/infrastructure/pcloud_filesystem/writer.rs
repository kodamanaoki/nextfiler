use super::models::UploadResponse;
use super::provider::{build_url, check_result, empty_upload_form, read_json};
use crate::application::auth_service::AuthService;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::{ProgressClock, fail_on_stall};
use crate::infrastructure::http_client::error_text;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

/// The size of the chunk read out for one send.
const SEND_CHUNK: usize = 64 * 1024;

/// The overwrite target: the parent folder and name of an existing file. A file of the same name is
/// overwritten **keeping the same fileid**.
pub(crate) struct UploadTarget {
    pub client: reqwest::Client,
    pub token: String,
    /// The base URL of the region resolved by `stat` (the one `PCloudProvider::api_call` decided).
    pub base: String,
    pub parent_folder_id: u64,
    pub name: String,
    /// The `pcloud://f…` to put in the not-found error.
    pub subject: String,
    /// Told when the server refuses the token (#3187). `None` in tests that do not need it.
    pub auth: Option<Arc<AuthService>>,
}

/// The write side (`open_write`). The bytes received are **accumulated in a temporary file** and
/// sent by an explicit `flush` as a single `PUT uploadfile` with a length (`Content-Length`).
/// pCloud requires the length (chunked transfer is not usable) and `size_hint` cannot be relied
/// on, so the length is fixed after accumulating.
///
/// **Nothing is sent on `Drop`** (it only discards). Sending an empty body on a route that is
/// interrupted right after creation, before the first `write`, would make the existing file being
/// overwritten 0 bytes (the Dropbox lesson in `project_cloud_create_and_naming`).
pub(crate) fn open_write(
    target: UploadTarget,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let spool = tempfile::tempfile().map_err(AppError::Io)?;
    Ok(Box::new(PCloudWriter {
        spool: Some(spool),
        written: 0,
        target: Some(target),
        progress: progress_callback,
        cancel: cancellation_token,
    }))
}

struct PCloudWriter {
    spool: Option<File>,
    written: u64,
    /// `None` once sent (prevents a double send).
    target: Option<UploadTarget>,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
}

fn is_cancelled(cancel: &Option<Arc<AtomicBool>>) -> bool {
    cancel
        .as_ref()
        .map(|c| c.load(Ordering::Relaxed))
        .unwrap_or(false)
}

impl Write for PCloudWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // `write_all` treats `ErrorKind::Interrupted` as a signal to retry, which loops forever.
        if is_cancelled(&self.cancel) {
            self.target = None;
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        let Some(spool) = self.spool.as_mut() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "pCloud upload already finalized",
            )
            .into_io(io::ErrorKind::Other));
        };
        spool.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(target) = self.target.take() else {
            return Ok(()); // Already sent (or already interrupted)
        };
        let Some(mut spool) = self.spool.take() else {
            return Ok(());
        };
        if is_cancelled(&self.cancel) {
            return Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            );
        }
        spool.flush()?;
        spool.seek(SeekFrom::Start(0))?;
        let len = self.written;
        let progress = self.progress.clone();
        let cancel = self.cancel.clone();
        block_on_async(upload(
            target,
            spool,
            len,
            progress,
            cancel,
            crate::infrastructure::http_client::CLOUD_IDLE_TIMEOUT,
        ))
        .map_err(io::Error::other)?
        .map_err(|e| e.to_io_error(io::ErrorKind::Other))
    }
}

/// A stream that reads the temporary file chunk by chunk and feeds it as the body. It reports the
/// running total sent to the progress callback and checks for cancellation at chunk boundaries.
struct SpoolStream {
    file: File,
    remaining: u64,
    sent: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Touched each time a chunk is handed out (and at the end), for the stall watch (#3184).
    clock: ProgressClock,
}

impl futures_core::Stream for SpoolStream {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.remaining == 0 {
            self.clock.touch();
            return Poll::Ready(None);
        }
        if is_cancelled(&self.cancel) {
            return Poll::Ready(Some(Err(
                ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
            )));
        }
        let want = (self.remaining as usize).min(SEND_CHUNK);
        let mut buf = vec![0u8; want];
        match self.file.read(&mut buf) {
            Ok(0) => Poll::Ready(Some(Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "spool file ended before the announced length",
            )
            .into_io(io::ErrorKind::UnexpectedEof)))),
            Ok(n) => {
                buf.truncate(n);
                self.remaining -= n as u64;
                self.sent += n as u64;
                self.clock.touch();
                if let Some(cb) = &self.progress {
                    cb(self.sent);
                }
                Poll::Ready(Some(Ok(buf)))
            }
            Err(e) => Poll::Ready(Some(Err(e))),
        }
    }
}

/// Sends `PUT uploadfile` once and checks the response too (`result` and the `metadata` array).
///
/// The whole file goes in one request, so `upload_timeout(len)` is only an outer cap (it is hours
/// for a large file). A stalled connection is caught by watching the body stream's progress: if
/// nothing is pulled for `idle` (the wait for the answer after the last piece included), the
/// request fails (#3184).
pub(super) async fn upload(
    target: UploadTarget,
    file: File,
    len: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    idle: std::time::Duration,
) -> Result<(), AppError> {
    let clock = ProgressClock::new();
    let folder = target.parent_folder_id.to_string();
    let url = build_url(
        &target.base,
        "uploadfile",
        &[
            ("folderid", &folder),
            ("filename", &target.name),
            ("nopartial", "1"),
        ],
    );
    let request = if len == 0 {
        // A 0-byte file is not sent with PUT (the server does not respond to a zero-length PUT for
        // about 2 minutes; see `empty_upload_form`). It is overwritten onto the same fileid with a
        // multipart POST that has an empty file part.
        let (content_type, form) = empty_upload_form(&target.name);
        target
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .header(reqwest::header::CONTENT_LENGTH, form.len())
            .body(form)
    } else {
        let stream = SpoolStream {
            file,
            remaining: len,
            sent: 0,
            progress,
            cancel,
            clock: clock.clone(),
        };
        target
            .client
            .put(url)
            // The length is required. A stream has no length, so it is set explicitly.
            .header(reqwest::header::CONTENT_LENGTH, len)
            .timeout(crate::infrastructure::http_client::upload_timeout(len))
            .body(reqwest::Body::wrap_stream(stream))
    };
    // The read of the answer's body is inside the watch too: `send()` completes at the headers,
    // and a body that stops after them would otherwise wait out the rest of the overall cap.
    let exchange = async {
        let resp = request
            .bearer_auth(&target.token)
            .send()
            .await
            .map_err(|e| {
                AppError::PCloudError(ErrorDetail::with_diagnostic(
                    "error-detail-upload-failed",
                    format!("uploadfile: {}", error_text(&e)),
                ))
            })?;
        read_json(resp, "uploadfile").await
    };
    let value = fail_on_stall(exchange, &clock, idle)
        .await
        // The body stopped moving (or the answer did not come) for the idle limit.
        .map_err(|_| {
            AppError::Io(
                ErrorDetail::key("error-detail-server-timeout").into_io(io::ErrorKind::TimedOut),
            )
        })?;
    let value = value.and_then(|value| check_result("uploadfile", value, &target.subject));
    let value = match value {
        Err(AppError::Unauthorized) => {
            // The server refused the token: pCloud has no refresh token to recover with (#3187).
            if let Some(auth) = &target.auth {
                auth.reject_unrenewable(&target.token);
            }
            return Err(AppError::Unauthorized);
        }
        other => other?,
    };
    let parsed: UploadResponse = serde_json::from_value(value).map_err(|e| {
        AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            format!("uploadfile: JSON parse error: {e}"),
        ))
    })?;
    if parsed.metadata.is_empty() {
        return Err(AppError::PCloudError(ErrorDetail::with_diagnostic(
            "error-detail-server-response-invalid",
            "uploadfile: empty metadata in response",
        )));
    }
    Ok(())
}
