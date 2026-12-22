use super::DropboxProvider;
use super::models::url_to_api_path;
use super::provider::check_dropbox_response;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::http_client::error_text;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

// When uploading 4MB or more of data, switch to an Upload Session and report progress per chunk.
// write_all blocks at the chunk boundary, so the processed_bytes counter in the caller's loop
// automatically reflects the number of bytes actually uploaded.
const CHUNK_SIZE: usize = 4 * 1024 * 1024; // 4MB

pub fn open_write(
    provider: &DropboxProvider,
    http: &CloudHttp<'_>,
    path: &Path,
    _size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    _cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy())?;
    let token = http.token.to_string();
    let client = http.upload_client.clone();
    let content_base_url = provider.content_base_url.clone();

    Ok(Box::new(DropboxWriter {
        api_path,
        token,
        client,
        content_base_url,
        buf: Vec::new(),
        progress_callback,
        session_id: None,
        session_offset: 0,
        uploaded: false,
    }))
}

struct DropboxWriter {
    api_path: String,
    token: String,
    client: reqwest::Client,
    content_base_url: String,
    buf: Vec<u8>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    /// The ID of the Upload Session. None means the session has not started.
    session_id: Option<String>,
    /// The number of bytes already uploaded to the session.
    session_offset: u64,
    /// Whether an upload request has **been sent** even once so far (success or failure does not
    /// matter, #1080).
    ///
    /// To create the actual item even for a 0-byte file, an empty body is sent if nothing has been
    /// sent yet, but the finalization also runs from `Drop`, so without this flag a file that was
    /// already sent would be overwritten with an empty body. The point is that **a failure also
    /// counts as "sent"**: if it were set only on success, `Drop` would send an empty body after a
    /// failed transfer, and a 0-byte file would appear at the destination that should have failed.
    ///
    /// Telling "a writer that was dropped without ever being written to" is the job of the
    /// `explicit` of [`finish`](Self::finish) (the roles differ, so both are needed).
    uploaded: bool,
}

impl DropboxWriter {
    /// Takes CHUNK_SIZE bytes out of the buffer and uploads them to the Upload Session.
    /// The first call starts the session, and later calls append to it.
    fn upload_chunk_blocking(&mut self) -> io::Result<()> {
        let chunk: Vec<u8> = self.buf.drain(..CHUNK_SIZE).collect();
        let offset = self.session_offset;
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        // Set it at the point a send is attempted (so that the `flush` from `Drop` does not send an
        // empty body even if the chunk fails).
        self.uploaded = true;

        let new_session_id = if let Some(sid) = self.session_id.take() {
            // Append the chunk to the existing session
            rt.block_on(async move {
                let arg = serde_json::json!({
                    "cursor": { "session_id": sid, "offset": offset },
                    "close": false,
                });
                let url = format!("{}/files/upload_session/append_v2", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .timeout(crate::infrastructure::http_client::upload_timeout(
                        chunk.len() as u64,
                    ))
                    .body(chunk)
                    .send()
                    .await
                    .map_err(|e| io::Error::other(error_text(&e)))?;
                check_dropbox_response(resp, "upload_session/append_v2")
                    .await
                    .map_err(io::Error::other)?;
                Ok::<String, io::Error>(sid)
            })?
        } else {
            // Start a new session and send the first chunk
            rt.block_on(async move {
                let arg = serde_json::json!({ "close": false });
                let url = format!("{}/files/upload_session/start", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .timeout(crate::infrastructure::http_client::upload_timeout(
                        chunk.len() as u64,
                    ))
                    .body(chunk)
                    .send()
                    .await
                    .map_err(|e| io::Error::other(error_text(&e)))?;
                let response = check_dropbox_response(resp, "upload_session/start")
                    .await
                    .map_err(io::Error::other)?;
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|e| io::Error::other(error_text(&e)))?;
                let json: serde_json::Value =
                    serde_json::from_slice(&bytes).map_err(io::Error::other)?;
                let session_id = json["session_id"]
                    .as_str()
                    .ok_or_else(|| {
                        ErrorDetail::with_diagnostic(
                            "error-detail-server-response-invalid",
                            "missing session_id in upload_session/start",
                        )
                        .into_io(io::ErrorKind::Other)
                    })?
                    .to_string();
                Ok::<String, io::Error>(session_id)
            })?
        };

        self.session_id = Some(new_session_id);
        self.session_offset += CHUNK_SIZE as u64;
        Ok(())
    }
}

impl Write for DropboxWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        // When the buffer reaches CHUNK_SIZE, upload an intermediate chunk.
        // This call blocks until the HTTP request completes, so by the time the caller's loop
        // updates file_processed_bytes += n, the chunk has surely reached Dropbox.
        if self.buf.len() >= CHUNK_SIZE {
            self.upload_chunk_blocking()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // An explicit `flush()` = the signal that the caller said "finalize with this". Only this
        // route allows finalizing an empty file; cleanup from `Drop` does not (#1080).
        self.finish(true)
    }
}

impl DropboxWriter {
    /// The finalization shared by `flush()` and `Drop`.
    ///
    /// `explicit` says whether it comes from an explicit `flush()`. **It is needed to tell this
    /// from the route where an unused writer is `Drop`ped**: `cross_fs_copy_items` performs the
    /// cancellation check and `reader.read()` right after creating the writer and before the first
    /// `write`, so if it is interrupted there, the writer reaches `Drop` without a single byte
    /// written. Sending here would leave an empty remnant for a new copy, and for an overwrite
    /// copy onto an existing file **the operation that was supposed to be interrupted would turn
    /// the destination into 0 bytes** (`mode: overwrite`).
    fn finish(&mut self, explicit: bool) -> io::Result<()> {
        let data = std::mem::take(&mut self.buf);
        let session_offset = self.session_offset;
        let total = session_offset + data.len() as u64;
        let api_path = self.api_path.clone();
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();
        let progress_callback = self.progress_callback.clone();
        let session_id = self.session_id.take();

        // Even when there is nothing to send, send an empty body **on an explicit `flush()` if
        // nothing has been sent yet** (#1080). Dropbox does not require creating the actual item
        // before writing (`requires_create_before_write` is false), so without sending here,
        // copying a 0-byte file would issue no HTTP at all and be treated as a success while no
        // file is created on the Dropbox side. Conversely, the following two must not send, and
        // both would cause a 0-byte overwrite of an existing file: already sent (the second call
        // from `Drop`), and the cleanup of an unused writer that never went through an explicit
        // `flush()`.
        if session_id.is_none() && data.is_empty() && (self.uploaded || !explicit) {
            return Ok(());
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        // State the body length explicitly (#1080). The last chunk can be empty, but reqwest does
        // not attach a length header to a zero-length body, so a server that requires a length
        // answers 411 Length Required (the IIS in front of Graph actually did so, i.e. #1077).
        let body_len = data.len();

        // Set it at the point a send is attempted (so that the second `flush` from `Drop` does not
        // send an empty body even on a failure).
        self.uploaded = true;

        rt.block_on(async move {
            if let Some(session_id) = session_id {
                // Finish the session and upload the remaining data
                let arg = serde_json::json!({
                    "cursor": { "session_id": session_id, "offset": session_offset },
                    "commit": {
                        "path": api_path,
                        "mode": "overwrite",
                        "autorename": false,
                        "mute": true,
                    }
                });
                let url = format!("{}/files/upload_session/finish", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .header(reqwest::header::CONTENT_LENGTH, body_len)
                    .timeout(crate::infrastructure::http_client::upload_timeout(
                        body_len as u64,
                    ))
                    .body(data)
                    .send()
                    .await
                    .map_err(|e| io::Error::other(error_text(&e)))?;
                check_dropbox_response(resp, "upload_session/finish")
                    .await
                    .map_err(io::Error::other)?;
            } else {
                // When no session has started (a small file), use the simple upload
                let arg = serde_json::json!({
                    "path": api_path,
                    "mode": "overwrite",
                    "autorename": false,
                    "mute": true,
                });
                let url = format!("{}/files/upload", content_base_url);
                let resp = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .header(reqwest::header::CONTENT_LENGTH, body_len)
                    .timeout(crate::infrastructure::http_client::upload_timeout(
                        body_len as u64,
                    ))
                    .body(data)
                    .send()
                    .await
                    .map_err(|e| io::Error::other(error_text(&e)))?;
                check_dropbox_response(resp, "upload")
                    .await
                    .map_err(io::Error::other)?;
            }

            if let Some(cb) = progress_callback {
                cb(total);
            }
            Ok(())
        })
    }
}

impl Drop for DropboxWriter {
    fn drop(&mut self) {
        // This is cleanup, so `explicit = false`. Leftover data or a session is finalized, but an
        // unused writer to which not a single byte was written sends nothing (#1080).
        let _ = self.finish(false);
    }
}
