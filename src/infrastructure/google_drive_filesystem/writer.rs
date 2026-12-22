use super::provider::extract_file_id;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::chunk_uploader::{ChunkUploader, GoogleDriveChunkStrategy, UploadChunk};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use crate::infrastructure::upload_config::{
    MAX_CHUNK_ATTEMPTS, SESSION_CHUNK_SIZE, SIMPLE_UPLOAD_LIMIT,
};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The Writer returned by `open_write`.
///
/// It uses one of two methods depending on the size (the same structure as OneDrive / SharePoint):
/// - `≤ SIMPLE_UPLOAD_LIMIT`: buffer the data and PATCH it all at once with `uploadType=media` on
///   `flush`.
/// - Otherwise (including an unknown size): start a resumable session and stream the data in chunks.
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
    // base_url=".../drive/v3". Uploads go under "/upload/drive/v3", so the suffix is removed.
    // In tests the mock URL does not contain "/drive/v3", so it is used as it is.
    let upload_base = http.base_url.replace("/drive/v3", "");

    let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

    if !use_session {
        let url = format!(
            "{}/upload/drive/v3/files/{}?uploadType=media",
            upload_base, file_id
        );
        return Ok(Box::new(GoogleDriveWriter {
            mode: GoogleDriveUploadMode::SimplePut {
                buffer: Vec::new(),
                url,
                token,
                client,
            },
        }));
    }

    // resumable: start a session and get the uploadUrl (= Location) that the chunks are sent to.
    let session_url = block_on_async(async {
        create_resumable_session(&client, &token, &upload_base, &file_id, size_hint)
            .await
            .map_err(AppError::Io)
    })
    .and_then(|r| r)?;

    let (tx, rx) = tokio::sync::mpsc::channel::<UploadChunk>(2);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<io::Result<()>>();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

    let task_future = background_upload_task(
        rx,
        result_tx,
        ack_tx,
        client,
        session_url,
        size_hint,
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

    Ok(Box::new(GoogleDriveWriter {
        mode: GoogleDriveUploadMode::UploadSession {
            chunk_buf: Vec::new(),
            tx: Some(tx),
            ack_rx,
            result_rx,
            _runtime: owned_runtime,
        },
    }))
}

/// PATCHes a small file all at once with `uploadType=media` (simple upload).
async fn do_simple_put(
    client: &reqwest::Client,
    token: &str,
    url: &str,
    bytes: Vec<u8>,
) -> io::Result<()> {
    let resp = client
        .patch(url)
        .bearer_auth(token)
        .timeout(crate::infrastructure::http_client::upload_timeout(
            bytes.len() as u64,
        ))
        .body(bytes)
        .send()
        .await
        .map_err(|e| io::Error::other(error_text(&e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ErrorDetail::with_diagnostic(
            "error-detail-upload-failed",
            format!("Google Drive upload: HTTP {} - {}", status, body),
        )
        .into_io(io::ErrorKind::Other));
    }
    Ok(())
}

/// Starts a resumable upload session and returns the `Location` (the session URI).
///
/// The file has already been created by `create_file`, so a `PATCH` that updates the content is used.
async fn create_resumable_session(
    client: &reqwest::Client,
    token: &str,
    upload_base: &str,
    file_id: &str,
    total_size: Option<u64>,
) -> io::Result<String> {
    let url = format!(
        "{}/upload/drive/v3/files/{}?uploadType=resumable",
        upload_base, file_id
    );
    let mut req = client.patch(&url).bearer_auth(token);
    if let Some(t) = total_size {
        req = req.header("X-Upload-Content-Length", t.to_string());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| io::Error::other(error_text(&e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ErrorDetail::with_diagnostic(
            "error-detail-upload-failed",
            format!("create resumable session: HTTP {} - {}", status, body),
        )
        .into_io(io::ErrorKind::Other));
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "resumable session response missing Location header",
            )
            .into_io(io::ErrorKind::Other)
        })?
        .to_string();
    Ok(location)
}

/// The task that sends chunks to the resumable session in the background.
/// It runs on the existing Tokio runtime and does not use `block_on_async`.
#[allow(clippy::too_many_arguments)]
async fn background_upload_task(
    rx: tokio::sync::mpsc::Receiver<UploadChunk>,
    result_tx: std::sync::mpsc::Sender<io::Result<()>>,
    ack_tx: std::sync::mpsc::Sender<()>,
    client: reqwest::Client,
    session_url: String,
    total_size: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancellation_token: Option<Arc<AtomicBool>>,
) {
    let strategy = GoogleDriveChunkStrategy::new(client, session_url, MAX_CHUNK_ATTEMPTS);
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

enum GoogleDriveUploadMode {
    /// `≤ SIMPLE_UPLOAD_LIMIT`: buffer the data and send a single PATCH on flush.
    SimplePut {
        buffer: Vec<u8>,
        url: String,
        token: String,
        client: reqwest::Client,
    },
    /// `> SIMPLE_UPLOAD_LIMIT`: send chunks to a background task and block `write()` on the ACK of
    /// each chunk, which applies backpressure at the actual upload speed. This makes the progress
    /// callback of the caller (`copy_one_item`) follow the actual upload progress.
    UploadSession {
        /// Accumulates bytes until they **exceed** `SESSION_CHUNK_SIZE`. The last chunk always
        /// stays here, and `flush()` sends it with `is_last = true` (#1553).
        chunk_buf: Vec<u8>,
        /// The sending side. `flush()` sends the last chunk and then sets it to `None`.
        tx: Option<tokio::sync::mpsc::Sender<UploadChunk>>,
        /// Receives `()` each time the upload of one chunk completes. `write()` blocks on it.
        ack_rx: std::sync::mpsc::Receiver<()>,
        /// Receives the final result of the background task.
        result_rx: std::sync::mpsc::Receiver<io::Result<()>>,
        /// The runtime created when there was no Tokio context (kept until the task completes).
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

struct GoogleDriveWriter {
    mode: GoogleDriveUploadMode,
}

impl Write for GoogleDriveWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.mode {
            GoogleDriveUploadMode::SimplePut { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            GoogleDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                result_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // Send to the background in units of SESSION_CHUNK_SIZE and wait for the ACK of each
                // chunk. Waiting for the ACK makes write() block until the actual upload completes.
                // Chunks are cut out only on a strictly-greater-than condition, so a chunk sent from
                // here can never be the last one (#1553).
                while chunk_buf.len() > SESSION_CHUNK_SIZE {
                    let data: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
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
                        // The ACK channel is cut = the background finished first. The disconnection
                        // itself is only a symptom, so return the real failure reason that was
                        // left behind (the HTTP status, etc.).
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
            GoogleDriveUploadMode::SimplePut {
                buffer,
                url,
                token,
                client,
            } => {
                if buffer.is_empty() {
                    return Ok(());
                }
                let bytes = std::mem::take(buffer);
                let client = client.clone();
                let token = token.clone();
                let url = url.clone();
                // block_on_async is enough for a single PUT of a small file.
                block_on_async(async move { do_simple_put(&client, &token, &url, bytes).await })
                    .map_err(io::Error::other)
                    .and_then(|r| r)
            }
            GoogleDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // Send the remainder that was held back as the last chunk (`is_last = true`).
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
                // Drop the sender to release the background task.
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
