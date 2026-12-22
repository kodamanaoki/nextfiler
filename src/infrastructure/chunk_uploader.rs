//! The generic chunked-upload foundation.
//!
//! Implementing the [`ChunkUploadStrategy`] trait makes it possible to support cloud storage
//! services with different specifications, such as the Microsoft Graph API, Google Drive and S3.
//! Orchestration (chunk sending, cancellation, progress, ACK) is handled by [`ChunkUploader`],
//! and the provider-specific HTTP sending logic is hidden inside the implementation of
//! [`ChunkUploadStrategy`].
//!
//! The end (the last chunk) rides in the same message as the data, as [`UploadChunk::is_last`].
//! A disconnected channel is not a signal of the end (#1553).

use crate::domain::error::ErrorDetail;
use crate::infrastructure::http_client::error_text;
use base64::Engine as _;
use sha1::{Digest as _, Sha1};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(test)]
mod tests;

// ─── Element type of the channel ──────────────────────────────────────────────

/// One chunk handed from the writer to the background task.
///
/// A type for putting the end in the same message as the data (#1553). The writer holds back the
/// last chunk and sends it with `is_last = true` on `flush()`, so the receiving side does not
/// infer the end from the state of the channel (`Disconnected` / `Empty` of `try_recv`).
pub(crate) struct UploadChunk {
    pub(crate) data: Vec<u8>,
    /// Whether this chunk is the end of the file (used to fix the total of Content-Range).
    pub(crate) is_last: bool,
}

/// Extracts the **real** failure reason that the background task left behind when the ACK channel
/// is cut.
///
/// What `ack_rx.recv()` in `write()` returns is merely the symptom "the sending side was
/// dropped", and it contains neither the HTTP status nor the Content-Range. [`ChunkUploader::run`]
/// always sends the result to `result_tx` before dropping `ack_tx` on the way out, so by the time
/// the ACK is cut the result has already arrived (or arrives right after). That is returned to
/// the caller as is.
pub(crate) fn upload_failure(
    result_rx: &std::sync::mpsc::Receiver<std::io::Result<()>>,
) -> std::io::Error {
    match result_rx.recv() {
        Ok(Err(e)) => e,
        Ok(Ok(())) => ErrorDetail::with_diagnostic(
            "error-detail-upload-interrupted",
            "upload task finished before all chunks were sent",
        )
        .into_io(std::io::ErrorKind::Other),
        Err(e) => ErrorDetail::with_diagnostic(
            "error-detail-upload-interrupted",
            format!("upload task ended without a result: {}", e),
        )
        .into_io(std::io::ErrorKind::Other),
    }
}

// ─── Provider-specific trait ──────────────────────────────────────────────────

/// The provider-specific strategy that handles the upload of one chunk.
///
/// # Implementation guide
/// - Retries are done on the implementation side (using
///   [`crate::infrastructure::async_utils::with_retry`] is recommended).
/// - `offset` is the byte position from the start of the file.
/// - When `is_last` is `true`, it indicates that this chunk is the end of the file (used to fix
///   the total field of Content-Range). The value is [`UploadChunk::is_last`] passed through as
///   is, i.e. the end the writer stated explicitly, so it can be trusted even when `total_size`
///   is `None`.
/// - `total_size` is `Some` only when the file size is known in advance.
pub(crate) trait ChunkUploadStrategy: Send + Sync {
    fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> impl std::future::Future<Output = std::io::Result<()>> + Send;

    /// The finalization step called exactly once after all chunks were sent successfully.
    ///
    /// Implement it for providers that need a `commit` after sending all parts to the upload
    /// session, such as Box. Microsoft Graph / Google Drive finalize with the response of the last
    /// chunk, so they need no finalization step and use the default implementation (a no-op) as
    /// is.
    fn finalize(&self) -> impl std::future::Future<Output = std::io::Result<()>> + Send {
        async { Ok(()) }
    }
}

// ─── Generic orchestrator ─────────────────────────────────────────────────────

/// The provider-independent chunked-upload orchestrator.
///
/// Handles channel management, cancellation checks, the progress callback and sending ACKs, and
/// delegates the HTTP sending to `S`.
pub(crate) struct ChunkUploader<S: ChunkUploadStrategy> {
    strategy: S,
}

impl<S: ChunkUploadStrategy> ChunkUploader<S> {
    pub(crate) fn new(strategy: S) -> Self {
        Self { strategy }
    }

    /// The main loop of the background task.
    ///
    /// - `rx`: the chunk data arriving from the caller (`write()`).
    /// - `result_tx`: sends the final result back to `flush()`.
    /// - `ack_tx`: sends an ACK each time the upload of one chunk completes, unblocking `write()`.
    pub(crate) async fn run(
        &self,
        mut rx: tokio::sync::mpsc::Receiver<UploadChunk>,
        result_tx: std::sync::mpsc::Sender<std::io::Result<()>>,
        ack_tx: std::sync::mpsc::Sender<()>,
        total_size: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        let mut offset: u64 = 0;
        let mut upload_result: std::io::Result<()> = Ok(());
        // Whether an explicit `is_last` was observed. A disconnected channel is no substitute.
        let mut saw_last = false;

        // The end arrives as `is_last`. Even if the channel closes (i.e. the writer is dropped
        // without sending the last chunk), it is not taken to be the end on its own.
        while let Some(chunk) = rx.recv().await {
            // Cancellation check
            if cancellation_token
                .as_ref()
                .is_some_and(|t| t.load(Ordering::Relaxed))
            {
                upload_result = Err(ErrorDetail::key("error-detail-upload-cancelled")
                    .into_io(std::io::ErrorKind::Interrupted));
                break;
            }

            let chunk_len = chunk.data.len() as u64;

            match self
                .strategy
                .upload_chunk(&chunk.data, offset, chunk.is_last, total_size)
                .await
            {
                Ok(()) => {
                    offset += chunk_len;
                    if let Some(cb) = &progress_callback {
                        cb(chunk_len);
                    }
                    // Send the ACK first to unblock write(). This order is the key; the other
                    // way round, the write() waiting for the ACK and the rx.recv().await
                    // waiting for the next chunk would form a circular deadlock.
                    let _ = ack_tx.send(());
                    if chunk.is_last {
                        // The last chunk has been sent. Proceed to finalization without waiting
                        // for the Sender to be dropped.
                        saw_last = true;
                        break;
                    }
                }
                Err(e) => {
                    // Breaking out of run() drops ack_tx and rx (the Receiver), so the writer
                    // side's ack_rx.recv() / blocking_send reliably return with an error and
                    // the failure propagates to the caller (the same treatment as the
                    // cancellation branch).
                    upload_result = Err(e);
                    break;
                }
            }
        }

        // Left without observing the last chunk = the writer was dropped without reaching
        // `flush()` (cancellation by the caller, a read failure, etc.). What has been sent is not
        // the whole file, so neither finalization nor a success report is made. If Box went
        // through here, it would commit only the ACKed parts and **finalize a partial file as a
        // finished product**.
        if upload_result.is_ok() && !saw_last {
            upload_result = Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                "upload ended before the final chunk was sent",
            )
            .into_io(std::io::ErrorKind::Other));
        }

        // Run finalization only when all parts were sent successfully (Box's commit, etc.).
        // The default implementation is a no-op, so Graph / Google Drive are unaffected.
        if upload_result.is_ok() {
            upload_result = self.strategy.finalize().await;
        }

        let _ = result_tx.send(upload_result);
    }
}

// ─── Microsoft Graph API implementation ───────────────────────────────────────

/// A strategy that conforms to the chunked-upload specification of the Microsoft Graph API.
///
/// Usable for both SharePoint and OneDrive.
/// Retry conditions: a network error or a 5xx server error.
pub(crate) struct GraphApiChunkStrategy {
    client: reqwest::Client,
    upload_url: String,
    max_attempts: u32,
}

impl GraphApiChunkStrategy {
    pub(crate) fn new(client: reqwest::Client, upload_url: String, max_attempts: u32) -> Self {
        Self {
            client,
            upload_url,
            max_attempts,
        }
    }

    fn build_content_range(
        offset: u64,
        chunk_len: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> String {
        let range_end = offset + chunk_len - 1;
        let total_str = if let Some(t) = total_size {
            t.to_string()
        } else if is_last {
            (offset + chunk_len).to_string()
        } else {
            "*".to_string()
        };
        format!("bytes {}-{}/{}", offset, range_end, total_str)
    }
}

impl ChunkUploadStrategy for GraphApiChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range = Self::build_content_range(offset, chunk_len, is_last, total_size);
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.upload_url)
                .header("Content-Range", &range)
                .header("Content-Length", chunk_len.to_string())
                .timeout(crate::infrastructure::http_client::upload_timeout(
                    chunk.len() as u64,
                ))
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // Network error: retryable
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(error_text(&e))),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: retryable
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx and others: fail immediately (no retry)
                        let body = r.text().await.unwrap_or_default();
                        return Err(ErrorDetail::with_diagnostic(
                            "error-detail-upload-failed",
                            format!("chunk ({}): {}", range, body),
                        )
                        .into_io(std::io::ErrorKind::Other));
                    }
                }
            }
        }
    }
}

// ─── Google Drive API implementation ──────────────────────────────────────────

/// A strategy that conforms to Google Drive's resumable upload specification.
///
/// Differences from the Graph API:
/// - The response for an intermediate chunk is `308 Resume Incomplete`, and for the last chunk
///   `200`/`201`. In reqwest a 308 is not included in `is_success()`, so `308` is explicitly
///   treated as success meaning "chunk accepted, continue" (using `GraphApiChunkStrategy` as is
///   would fail on an intermediate chunk).
/// - The chunk PUT carries no Authorization header, because the session URI itself is already
///   authenticated.
///
/// Building the Content-Range is shared with the Graph implementation, so that of
/// `GraphApiChunkStrategy` is reused.
/// Retry conditions: a network error or a 5xx server error.
pub(crate) struct GoogleDriveChunkStrategy {
    client: reqwest::Client,
    session_url: String,
    max_attempts: u32,
}

impl GoogleDriveChunkStrategy {
    pub(crate) fn new(client: reqwest::Client, session_url: String, max_attempts: u32) -> Self {
        Self {
            client,
            session_url,
            max_attempts,
        }
    }
}

impl ChunkUploadStrategy for GoogleDriveChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range =
            GraphApiChunkStrategy::build_content_range(offset, chunk_len, is_last, total_size);
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.session_url)
                .header("Content-Range", &range)
                .header("Content-Length", chunk_len.to_string())
                .timeout(crate::infrastructure::http_client::upload_timeout(
                    chunk.len() as u64,
                ))
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // Network error: retryable
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(error_text(&e))),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // 200/201: upload complete.
                        return Ok(());
                    } else if status == reqwest::StatusCode::PERMANENT_REDIRECT && !is_last {
                        // 308 Resume Incomplete: intermediate chunk accepted → continue.
                        // A 308 for the last chunk means incomplete, so it is not treated as
                        // success and goes to the failure branch below.
                        // Whether it is the end is decided only by the `is_last` the writer
                        // stated explicitly (#1553).
                        // total_size is no basis for the decision in an upload of unknown size.
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: retryable
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx, a 308 for the last chunk, others: fail immediately (no retry)
                        let body = r.text().await.unwrap_or_default();
                        return Err(ErrorDetail::with_diagnostic(
                            "error-detail-upload-failed",
                            format!("chunk ({}): {}", range, body),
                        )
                        .into_io(std::io::ErrorKind::Other));
                    }
                }
            }
        }
    }
}

// ─── Box API implementation ───────────────────────────────────────────────────

/// A strategy that conforms to Box's chunked-upload specification.
///
/// Differences from Graph / Google Drive:
/// - Each part is sent to `PUT {upload}/files/upload_sessions/{id}`, with
///   `Digest: sha=<base64(SHA-1(part))>` attached per part. The `part` objects of the responses
///   have to be collected and sent together at `finalize` (commit).
/// - After all parts are sent, `POST .../commit` is called, and the file is finalized only once
///   the whole-file `Digest: sha=<base64(SHA-1(file))>` and the collected array of parts are
///   sent.
/// - The `Content-Range` total of each part is always known (chunked only when the total size is
///   known).
///
/// The collection of the `part` of the part PUT responses and the whole-file SHA-1 are held as
/// internal mutable state.
/// Retry conditions: a network error or a 5xx server error.
pub(crate) struct BoxChunkStrategy {
    client: reqwest::Client,
    token: String,
    /// The part PUT destination (`{upload}/files/upload_sessions/{session_id}`).
    part_url: String,
    /// The commit destination (`{upload}/files/upload_sessions/{session_id}/commit`).
    commit_url: String,
    max_attempts: u32,
    /// Collects the `part` objects returned by the part PUTs in sending order (for commit).
    parts: std::sync::Mutex<Vec<serde_json::Value>>,
    /// The SHA-1 of the whole file (for the `Digest` header of commit). Updated each time a part
    /// is sent.
    whole_sha1: std::sync::Mutex<Sha1>,
}

impl BoxChunkStrategy {
    pub(crate) fn new(
        client: reqwest::Client,
        token: String,
        part_url: String,
        commit_url: String,
        max_attempts: u32,
    ) -> Self {
        Self {
            client,
            token,
            part_url,
            commit_url,
            max_attempts,
            parts: std::sync::Mutex::new(Vec::new()),
            whole_sha1: std::sync::Mutex::new(Sha1::new()),
        }
    }

    /// Box's `Digest` header value (`sha=...`): the SHA-1 of a byte sequence in base64
    /// (standard).
    fn digest_header(bytes: &[u8]) -> String {
        let mut hasher = Sha1::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        format!(
            "sha={}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        )
    }
}

impl ChunkUploadStrategy for BoxChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let chunk_len = chunk.len() as u64;
        let range =
            GraphApiChunkStrategy::build_content_range(offset, chunk_len, is_last, total_size);
        let part_digest = Self::digest_header(chunk);
        // Update the whole-file SHA-1 in part order (for commit).
        if let Ok(mut h) = self.whole_sha1.lock() {
            h.update(chunk);
        }
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .put(&self.part_url)
                .bearer_auth(&self.token)
                .header("Digest", &part_digest)
                .header("Content-Range", &range)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .timeout(crate::infrastructure::http_client::upload_timeout(
                    chunk.len() as u64,
                ))
                .body(chunk.to_vec())
                .send()
                .await;

            match resp {
                // Network error: retryable
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(error_text(&e))),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // Collect the `part` object of the response (required by commit).
                        let body: serde_json::Value = r
                            .json()
                            .await
                            .map_err(|e| std::io::Error::other(error_text(&e)))?;
                        let part = body.get("part").cloned().ok_or_else(|| {
                            ErrorDetail::with_diagnostic(
                                "error-detail-server-response-invalid",
                                "Box upload part response missing 'part'",
                            )
                            .into_io(std::io::ErrorKind::Other)
                        })?;
                        if let Ok(mut parts) = self.parts.lock() {
                            parts.push(part);
                        }
                        return Ok(());
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        // 5xx: retryable
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        // 4xx and others: fail immediately (no retry)
                        let body = r.text().await.unwrap_or_default();
                        return Err(ErrorDetail::with_diagnostic(
                            "error-detail-upload-failed",
                            format!("Box part ({}): {}", range, body),
                        )
                        .into_io(std::io::ErrorKind::Other));
                    }
                }
            }
        }
    }

    /// Sends all the collected parts and the whole-file SHA-1 to the `commit` endpoint and
    /// finalizes the file.
    async fn finalize(&self) -> std::io::Result<()> {
        let parts = self.parts.lock().map(|p| p.clone()).unwrap_or_default();
        let whole_digest = {
            let hasher = self
                .whole_sha1
                .lock()
                .map_err(|_| {
                    ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        "whole-file SHA-1 mutex poisoned",
                    )
                    .into_io(std::io::ErrorKind::Other)
                })?
                .clone();
            let digest = hasher.finalize();
            format!(
                "sha={}",
                base64::engine::general_purpose::STANDARD.encode(digest)
            )
        };
        let body = serde_json::json!({ "parts": parts });
        let mut attempt = 0u32;

        loop {
            attempt += 1;
            let resp = self
                .client
                .post(&self.commit_url)
                .bearer_auth(&self.token)
                .header("Digest", &whole_digest)
                .json(&body)
                .send()
                .await;

            match resp {
                Err(_e) if attempt < self.max_attempts => {
                    tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                        .await;
                }
                Err(e) => return Err(std::io::Error::other(error_text(&e))),
                Ok(r) => {
                    let status = r.status();
                    if status.is_success() {
                        // 201 Created: finalization complete.
                        return Ok(());
                    } else if status == reqwest::StatusCode::ACCEPTED && attempt < self.max_attempts
                    {
                        // 202 Accepted: still processing asynchronously. Retry the commit after
                        // Retry-After.
                        let retry_after = r
                            .headers()
                            .get(reqwest::header::RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(1);
                        tokio::time::sleep(std::time::Duration::from_secs(retry_after)).await;
                    } else if status.is_server_error() && attempt < self.max_attempts {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            500 * u64::from(attempt),
                        ))
                        .await;
                    } else {
                        let body = r.text().await.unwrap_or_default();
                        return Err(ErrorDetail::with_diagnostic(
                            "error-detail-upload-failed",
                            format!("Box commit: HTTP {} - {}", status, body),
                        )
                        .into_io(std::io::ErrorKind::Other));
                    }
                }
            }
        }
    }
}
