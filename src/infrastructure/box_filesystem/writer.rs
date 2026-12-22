use super::provider::{create_upload_session, extract_file_id, upload_base};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::{BoxChunkStrategy, ChunkUploader, UploadChunk};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::upload_config::MAX_CHUNK_ATTEMPTS;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A file of this size or larger uses a chunked upload session.
/// Anything smaller (and an unknown size) is sent by a simple upload (one multipart request).
/// Box's chunked upload requires the total size when the session is created, so it cannot be
/// used when the size is unknown.
const CHUNK_THRESHOLD: u64 = 20 * 1024 * 1024;

/// The Writer returned by `open_write`.
///
/// Two methods are used depending on the size (the same structure as the Google Drive writer):
/// - `≤ CHUNK_THRESHOLD` (including an unknown size): buffers, and on `flush` uploads the new
///   version in one multipart request.
/// - `> CHUNK_THRESHOLD`: starts a chunked upload session and streams in units of the
///   server-specified `part_size` (the per-part SHA-1 plus the whole-file SHA-1 commit are
///   handled by `BoxChunkStrategy`).
pub fn open_write(
    http: &CloudHttp<'_>,
    path: &Path,
    size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let file_id = extract_file_id(path);
    let token = http.token.to_string();
    let client = http.upload_client.clone();
    let upload_base = upload_base(http.base_url);

    let use_session = size_hint.is_some_and(|s| s > CHUNK_THRESHOLD);

    if !use_session {
        let url = format!("{}/files/{}/content", upload_base, file_id);
        return Ok(Box::new(BoxWriter {
            mode: BoxUploadMode::Simple {
                buffer: Vec::new(),
                url,
                token,
                client,
            },
        }));
    }

    // chunked: start a session to obtain the part_size and the actual endpoints assigned by Box.
    // The upload host of the part PUT / commit URLs can change by region and so on, so always use
    // the session_endpoints of the response instead of building them yourself.
    let total_size = size_hint;
    let session = block_on_async(create_upload_session(
        http,
        &file_id,
        size_hint.unwrap_or(0),
    ))
    .and_then(|r| r)?;
    let part_size = session.part_size.max(1) as usize;
    let part_url = session.session_endpoints.upload_part;
    let commit_url = session.session_endpoints.commit;

    let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<io::Result<()>>();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

    let task_future = background_upload_task(
        rx,
        result_tx,
        ack_tx,
        client,
        token,
        part_url,
        commit_url,
        total_size,
        progress_callback,
        cancellation_token,
    );

    let owned_runtime = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(task_future);
            None
        }
        Err(_) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|e| AppError::Io(io::Error::other(e.to_string())))?;
            rt.spawn(task_future);
            Some(rt)
        }
    };

    Ok(Box::new(BoxWriter {
        mode: BoxUploadMode::Session {
            chunk_buf: Vec::new(),
            part_size,
            tx: Some(tx),
            ack_rx,
            result_rx,
            _runtime: owned_runtime,
        },
    }))
}

/// Uploads a small file as a new version in one multipart request.
///
/// Box's upload / upload version requires the `attributes` (JSON) part before `file`.
/// A new version changes neither the name nor the parent, so an empty object is sent.
async fn do_simple_upload(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> io::Result<()> {
    let bytes_len = bytes.len() as u64;
    let form = reqwest::multipart::Form::new()
        .text("attributes", "{}")
        .part(
            "file",
            reqwest::multipart::Part::bytes(bytes).file_name("file"),
        );
    let resp = client
        .post(url)
        .bearer_auth(token)
        .timeout(crate::infrastructure::http_client::upload_timeout(
            bytes_len,
        ))
        .multipart(form)
        .send()
        .await
        .map_err(|e| io::Error::other(error_text(&e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ErrorDetail::with_diagnostic(
            "error-detail-upload-failed",
            format!("Box upload: HTTP {} - {}", status, body),
        )
        .into_io(io::ErrorKind::Other));
    }
    Ok(())
}

/// The task that sends parts to a chunked upload session in the background and commits at the end.
/// It runs on an existing Tokio runtime and does not use `block_on_async`.
#[allow(clippy::too_many_arguments)]
async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<UploadChunk>,
    result_tx: std::sync::mpsc::Sender<io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    token: String,
    part_url: String,
    commit_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) {
    let strategy = BoxChunkStrategy::new(client, token, part_url, commit_url, MAX_CHUNK_ATTEMPTS);
    let uploader = ChunkUploader::new(strategy);
    uploader
        .run(
            rx,
            result_tx,
            ack_tx,
            total_size,
            progress_callback,
            cancellation_token,
        )
        .await;
}

enum BoxUploadMode {
    /// `≤ CHUNK_THRESHOLD`: buffers, and on flush sends a multipart POST exactly once.
    Simple {
        buffer: Vec<u8>,
        url: String,
        token: String,
        client: reqwest::Client,
    },
    /// `> CHUNK_THRESHOLD`: sends parts to the background task in units of `part_size`, and
    /// applies backpressure by blocking `write()` on the ACK of each part.
    Session {
        /// Accumulates bytes until they **exceed** `part_size`. The last part always stays here,
        /// and `flush()` sends it with `is_last = true` (#1553).
        chunk_buf: Vec<u8>,
        /// The number of bytes of one part specified by the server (honored strictly except for
        /// the last part).
        part_size: usize,
        /// The sending side. `flush()` sends the last part and then sets it to `None`.
        tx: Option<tokio::sync::mpsc::Sender<UploadChunk>>,
        /// Receives `()` each time the upload of one part completes. `write()` blocks on this.
        ack_rx: std::sync::mpsc::Receiver<()>,
        /// Receives the final result of the background task (including the commit).
        result_rx: std::sync::mpsc::Receiver<io::Result<()>>,
        /// The runtime created when there was no Tokio context (kept until the task completes).
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

struct BoxWriter {
    mode: BoxUploadMode,
}

impl Write for BoxWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.mode {
            BoxUploadMode::Simple { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            BoxUploadMode::Session {
                chunk_buf,
                part_size,
                tx,
                ack_rx,
                result_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // Send to the background in units of part_size and wait for the ACK of each part.
                // Waiting for the ACK blocks write() until the actual upload completes.
                // The cut is made on strictly-greater-than, so a part sent from here can never be
                // the last one (#1553). Box's requirement that every part except the last is
                // exactly part_size is also kept.
                while chunk_buf.len() > *part_size {
                    let data: Vec<u8> = chunk_buf.drain(..*part_size).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender
                            .blocking_send(UploadChunk {
                                data,
                                is_last: false,
                            })
                            .map_err(|e| {
                                ErrorDetail::with_diagnostic(
                                    "error-detail-upload-interrupted",
                                    format!("upload task terminated unexpectedly: {}", e),
                                )
                                .into_io(io::ErrorKind::Other)
                            })?;
                        // The ACK channel closing = the background finished first. The
                        // disconnection itself is a symptom, so return the real reason for the
                        // failure that was left behind (the HTTP status and so on).
                        if ack_rx.recv().is_err() {
                            return Err(crate::infrastructure::chunk_uploader::upload_failure(
                                result_rx,
                            ));
                        }
                    }
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.mode {
            BoxUploadMode::Simple {
                buffer,
                url,
                token,
                client,
            } => {
                // Upload even an empty file (a new 0-byte version) to settle its content.
                let bytes = std::mem::take(buffer);
                let client = client.clone();
                let token = token.clone();
                let url = url.clone();
                block_on_async(async move { do_simple_upload(&client, &token, &url, bytes).await })
                    .map_err(io::Error::other)
                    .and_then(|r| r)
            }
            BoxUploadMode::Session {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // Send the remainder that was held back as the last part (`is_last = true`).
                let remaining = std::mem::take(chunk_buf);
                if !remaining.is_empty()
                    && let Some(sender) = tx.as_ref()
                {
                    sender
                        .blocking_send(UploadChunk {
                            data: remaining,
                            is_last: true,
                        })
                        .map_err(|e| {
                            ErrorDetail::with_diagnostic(
                                "error-detail-upload-interrupted",
                                format!("upload task terminated unexpectedly: {}", e),
                            )
                            .into_io(io::ErrorKind::Other)
                        })?;
                }
                // Drop the sender to release the background task (the commit runs).
                *tx = None;
                result_rx.recv().map_err(|e| {
                    ErrorDetail::with_diagnostic(
                        "error-detail-upload-interrupted",
                        format!("upload task did not return a result: {}", e),
                    )
                    .into_io(io::ErrorKind::Other)
                })?
            }
        }
    }
}
