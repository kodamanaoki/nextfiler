//! The transfer streams of MEGA (#2536). They bridge synchronous [`Read`] / [`Write`] and the HTTP
//! transfer of the encrypted contents.
//!
//! # Download
//!
//! It GETs the range of the temporary URL obtained with `g` (`<url>/<start>-<end>`) with
//! [`spawn_streaming_download`], shared with the cloud FSs, and decrypts the ciphertext it receives
//! in order with AES-128-CTR. **Only when everything has been read** is the meta MAC, folded from the
//! chunk MACs, checked against the value of the node key, and if they disagree the read ends with an
//! error (the SDK too fails a mismatch with `EKEY`). A range read that reads only the beginning
//! (a preview, etc.) cannot be checked, so it is not checked. If the body ends without reaching the
//! length it claimed, it is `UnexpectedEof` (content cut off midway is not handed over as complete
//! content).
//!
//! # Upload
//!
//! `u` **asks for the total size first**, so if the size is known the data is streamed as it is, and
//! if not it is accumulated in a temporary file and then streamed at `flush`. The content takes a
//! MAC at each chunk boundary ([`chunk_boundaries`]), is encrypted with CTR, and is sent with
//! `POST <url>/<offset>`. The response to the last chunk is the completion token, and `flush` turns
//! it into a node with `p` (key = a random AES key, nonce and meta MAC packed and wrapped with the
//! master key; attributes = the name).
//!
//! # `Drop` does not commit (it aborts)
//!
//! On cancellation or a read failure the common layer (`cross_fs_copy_items`) **drops the writer
//! without calling `flush()`**. With MEGA nothing appears unless the completion token is turned
//! into a node with `p`, so only `flush` sends `p`, and drop merely stops the sending thread. What
//! was sent partway leaves nothing at the destination (overwriting an existing file also happens
//! through `ov` of `p`, so drop leaves the existing file unchanged).

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::mega_filesystem::client::{MegaClient, RawNode, UploadChunkResponse};
use crate::infrastructure::mega_filesystem::crypto::{
    FileKey, aes_ctr_apply, aes_ecb_encrypt, b64_encode, chunk_boundaries, chunk_mac,
    condense_macs, encrypt_attributes, pack_file_key,
};
use crate::infrastructure::mega_filesystem::error::map_http_status;
use serde_json::{Value, json};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

/// The number of chunks kept in flight in an upload (a chunk is at most 1 MiB, so it fits within a
/// few MiB).
const UPLOAD_CHANNEL_CAPACITY: usize = 4;
/// The number of times to retry sending one chunk (MEGA accepts a resend to the same offset).
const CHUNK_ATTEMPTS: u32 = 3;
/// The wait when a download gets 429 (throttling by the storage server) (0.5 seconds, the same as
/// the SDK).
const THROTTLE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// The upper limit on the number of re-fetches on 429 (including the first attempt).
const THROTTLE_ATTEMPTS: u32 = 4;

// ─── Download ────────────────────────────────────────────────────────

/// Returns the content of a file as a synchronous [`Read`].
///
/// - `size`: the size of the node. If 0 it returns empty without communicating.
/// - `limit`: the upper limit of bytes to read from the start. If `Some` it fetches only the range
///   and does not check the MAC.
pub fn open_reader(
    client: &MegaClient,
    handle: &str,
    key: FileKey,
    size: u64,
    limit: Option<u64>,
) -> Result<Box<dyn Read + Send>, AppError> {
    let end = limit.map_or(size, |l| l.min(size));
    if end == 0 {
        return Ok(Box::new(io::empty()));
    }
    let ticket = block_on_async(client.download_url(handle, None))??;
    let mut attempt = 0;
    let inner = loop {
        attempt += 1;
        let request = client.download_request(&ticket.url, 0, end - 1);
        // A marker that carries out of the check whether it was a 429 (not distinguished by the
        // wording of the error).
        let throttled = Arc::new(AtomicBool::new(false));
        let mark = throttled.clone();
        let opened = spawn_streaming_download(request, move |response| async move {
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            if status.as_u16() == 429 {
                mark.store(true, Ordering::Relaxed);
            }
            let time_left = response
                .headers()
                .get("x-mega-time-left")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            Err(map_http_status(status, time_left, "MEGA download"))
        });
        match opened {
            Ok(reader) => break reader,
            // Temporary throttling by the storage server. As in the SDK, wait 0.5 seconds and fetch
            // the same range again.
            Err(_) if throttled.load(Ordering::Relaxed) && attempt < THROTTLE_ATTEMPTS => {
                std::thread::sleep(THROTTLE_WAIT);
            }
            Err(e) => return Err(e),
        }
    };
    Ok(Box::new(DecryptingReader::new(
        inner,
        key,
        end,
        limit.is_none() || end == size,
    )))
}

/// A reader that hands over the ciphertext while decrypting it with CTR, and checks the meta MAC
/// once everything has been read.
pub struct DecryptingReader<R> {
    inner: R,
    key: FileKey,
    /// The total number of bytes to read.
    total: u64,
    /// The number of bytes handed over so far (= the position to decrypt next).
    pos: u64,
    /// Whether this is a read of the whole (if false the MAC is not checked).
    verify: bool,
    /// The sequence of `(start, length)` of the chunks not yet closed (used only when checking).
    chunks: std::vec::IntoIter<(u64, u64)>,
    current: Option<(u64, u64)>,
    /// The plaintext of the current chunk.
    chunk_plain: Vec<u8>,
    macs: Vec<[u8; 16]>,
    finished: bool,
}

impl<R: Read> DecryptingReader<R> {
    pub fn new(inner: R, key: FileKey, total: u64, verify: bool) -> Self {
        let mut chunks = if verify {
            chunk_boundaries(total).into_iter()
        } else {
            Vec::new().into_iter()
        };
        let current = chunks.next();
        Self {
            inner,
            key,
            total,
            pos: 0,
            verify,
            chunks,
            current,
            chunk_plain: Vec::new(),
            macs: Vec::new(),
            finished: false,
        }
    }

    /// Distributes the plaintext into chunks and takes the MAC of the chunks that closed.
    fn feed_mac(&mut self, mut plain: &[u8]) {
        while !plain.is_empty() {
            let Some((start, len)) = self.current else {
                return;
            };
            let room = (start + len - self.pos_of_chunk_fill()) as usize;
            let take = room.min(plain.len());
            self.chunk_plain.extend_from_slice(&plain[..take]);
            plain = &plain[take..];
            if self.chunk_plain.len() as u64 == len {
                self.macs.push(chunk_mac(
                    &self.key.aes_key,
                    &self.key.nonce,
                    &self.chunk_plain,
                ));
                self.chunk_plain.clear();
                self.current = self.chunks.next();
            }
        }
    }

    /// How far the current chunk has been filled (absolute position).
    fn pos_of_chunk_fill(&self) -> u64 {
        self.current.map_or(0, |(start, _)| start) + self.chunk_plain.len() as u64
    }

    fn finish(&mut self) -> io::Result<()> {
        self.finished = true;
        if self.pos < self.total {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-download-failed",
                format!("ended after {} of {} bytes", self.pos, self.total),
            )
            .into_io(io::ErrorKind::UnexpectedEof));
        }
        if self.verify && condense_macs(&self.macs, &self.key.aes_key) != self.key.meta_mac {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-mega-integrity",
                "MAC mismatch",
            )
            .into_io(io::ErrorKind::InvalidData));
        }
        Ok(())
    }
}

impl<R: Read> Read for DecryptingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        // Do not hand over more than the claimed length (cut it even if the server returns extra).
        let want = buf.len().min((self.total - self.pos) as usize);
        if want == 0 {
            self.finish()?;
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            self.finish()?;
            return Ok(0);
        }
        aes_ctr_apply(&self.key.aes_key, &self.key.nonce, self.pos, &mut buf[..n]);
        if self.verify {
            self.feed_mac(&buf[..n]);
        }
        self.pos += n as u64;
        Ok(n)
    }
}

// ─── Upload ──────────────────────────────────────────────────────────

/// The error of an upload stopped by the user.
fn upload_cancelled() -> io::Error {
    ErrorDetail::key("error-detail-upload-cancelled").into_io(io::ErrorKind::Other)
}

/// The destination of an upload, and what is needed to turn it into a node.
pub struct UploadTarget {
    /// The handle of the parent folder.
    pub parent: String,
    /// The name of the file to create.
    pub name: String,
    /// The existing node to overwrite (`ov` of `p`). `None` for a new file.
    pub overwrite: Option<String>,
    /// The master key (wraps the node key).
    pub master_key: [u8; 16],
}

/// Called when turning it into a node succeeds (the FS reflects it into the tree).
pub type OnCreated = Box<dyn FnOnce(&[RawNode]) + Send>;

/// What is handed to the sending thread.
struct Chunk {
    offset: u64,
    body: Vec<u8>,
}

/// The part that cuts the content into chunks, takes the MAC, encrypts, and hands it to the sending
/// thread.
struct ChunkPipeline {
    key: [u8; 16],
    nonce: [u8; 8],
    size: u64,
    boundaries: std::vec::IntoIter<(u64, u64)>,
    current: Option<(u64, u64)>,
    buf: Vec<u8>,
    sent: u64,
    macs: Vec<[u8; 16]>,
    tx: Option<tokio::sync::mpsc::Sender<Chunk>>,
    done: mpsc::Receiver<io::Result<String>>,
}

impl ChunkPipeline {
    /// Obtains the URL with `u` and starts the sending thread.
    fn start(
        client: Arc<MegaClient>,
        size: u64,
        key: [u8; 16],
        nonce: [u8; 8],
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, AppError> {
        let url = block_on_async(client.upload_url(size, None))??;
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Chunk>(UPLOAD_CHANNEL_CAPACITY);
        let (done_tx, done_rx) = mpsc::channel::<io::Result<String>>();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = done_tx.send(Err(ErrorDetail::with_diagnostic(
                        "error-detail-client-start-failed",
                        format!("Tokio runtime for the MEGA upload: {e}"),
                    )
                    .into_io(io::ErrorKind::Other)));
                    return;
                }
            };
            let outcome = rt.block_on(async move {
                let mut token = None;
                while let Some(chunk) = rx.recv().await {
                    if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                        return Err(upload_cancelled());
                    }
                    let mut attempt = 0;
                    let response = loop {
                        attempt += 1;
                        match client
                            .upload_chunk(&url, chunk.offset, chunk.body.clone())
                            .await
                        {
                            Ok(r) => break r,
                            // Only a communication failure is resent to the same offset. An error
                            // with a negative-number response, or a response that cannot be
                            // interpreted (`InvalidData`), does not change on a resend, so it is
                            // not sent again.
                            Err(AppError::Io(e))
                                if attempt < CHUNK_ATTEMPTS
                                    && e.kind() != io::ErrorKind::InvalidData =>
                            {
                                log::debug!("MEGA upload chunk retry after: {e}");
                                continue;
                            }
                            Err(e) => return Err(e.to_io_error(io::ErrorKind::Other)),
                        }
                    };
                    if let UploadChunkResponse::Completed(t) = response {
                        token = Some(t);
                    }
                }
                // The sender end went down. The marker of commitment (all chunks have been sent) is
                // held by the caller, so only the presence or absence of the token is returned here.
                token.ok_or_else(|| {
                    ErrorDetail::with_diagnostic(
                        "error-detail-upload-interrupted",
                        "no completion token",
                    )
                    .into_io(io::ErrorKind::Other)
                })
            });
            let _ = done_tx.send(outcome);
        });
        let mut boundaries = chunk_boundaries(size).into_iter();
        let current = boundaries.next();
        Ok(Self {
            key,
            nonce,
            size,
            boundaries,
            current,
            buf: Vec::new(),
            sent: 0,
            macs: Vec::new(),
            tx: Some(tx),
            done: done_rx,
        })
    }

    /// If the sending thread has already finished, takes out the reason.
    fn sender_failure(&mut self) -> io::Error {
        self.tx.take();
        match self.done.recv() {
            Ok(Err(e)) => e,
            _ => ErrorDetail::with_diagnostic("error-detail-upload-interrupted", "aborted")
                .into_io(io::ErrorKind::Other),
        }
    }

    fn send(&mut self, offset: u64, body: Vec<u8>) -> io::Result<()> {
        let Some(tx) = self.tx.as_ref() else {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "MEGA upload already finished",
            )
            .into_io(io::ErrorKind::Other));
        };
        // If full, block to apply backpressure (the caller is the job's worker thread).
        if tx.blocking_send(Chunk { offset, body }).is_err() {
            return Err(self.sender_failure());
        }
        Ok(())
    }

    fn push(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let Some((start, len)) = self.current else {
                return Err(ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    format!(
                        "MEGA upload received more than the declared {} bytes",
                        self.size
                    ),
                )
                .into_io(io::ErrorKind::Other));
            };
            let room = (len as usize) - self.buf.len();
            let take = room.min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() as u64 == len {
                let mut body = std::mem::take(&mut self.buf);
                self.macs.push(chunk_mac(&self.key, &self.nonce, &body));
                aes_ctr_apply(&self.key, &self.nonce, start, &mut body);
                self.send(start, body)?;
                self.sent = start + len;
                self.current = self.boundaries.next();
            }
        }
        Ok(())
    }

    /// Confirms that all chunks have been sent, and returns the completion token and the meta MAC.
    fn finish(mut self) -> io::Result<(String, [u8; 8])> {
        if self.sent != self.size || self.current.is_some() {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-upload-interrupted",
                format!(
                    "got {} of the declared {} bytes",
                    self.sent + self.buf.len() as u64,
                    self.size
                ),
            )
            .into_io(io::ErrorKind::Other));
        }
        if self.size == 0 {
            // Even for 0 bytes, sending an empty POST once returns a completion token (measurement).
            self.send(0, Vec::new())?;
        }
        self.tx.take();
        let token = match self.done.recv() {
            Ok(result) => result?,
            Err(_) => {
                return Err(ErrorDetail::with_diagnostic(
                    "error-detail-upload-interrupted",
                    "the upload thread ended without reporting a result",
                )
                .into_io(io::ErrorKind::Other));
            }
        };
        Ok((token, condense_macs(&self.macs, &self.key)))
    }
}

/// The stage of a write.
enum Mode {
    /// The size is known: stream as is.
    Streaming(ChunkPipeline),
    /// The size is unknown: accumulate in a temporary file and stream at `flush`. It is a temporary
    /// file with no name (the OS deletes it when closed), so even on an abnormal exit it leaves no
    /// debris in `%TEMP%`.
    Spooling(std::fs::File),
    /// Committed or already aborted.
    Done,
}

/// The writer for uploading to MEGA. **Server-side errors are settled at `flush`.**
pub struct MegaWriter {
    client: Arc<MegaClient>,
    target: UploadTarget,
    key: [u8; 16],
    nonce: [u8; 8],
    mode: Mode,
    written: u64,
    progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    on_created: Option<OnCreated>,
}

impl MegaWriter {
    /// Creates the writer. If there is a `size_hint`, it sends `u` now and starts streaming.
    pub fn start(
        client: Arc<MegaClient>,
        target: UploadTarget,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        on_created: OnCreated,
    ) -> Result<Self, AppError> {
        Self::start_with_key(
            client,
            target,
            size_hint,
            progress,
            cancel,
            on_created,
            rand::random(),
            rand::random(),
        )
    }

    /// Creates it with the key and nonce specified (to fix the ciphertext in tests).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_with_key(
        client: Arc<MegaClient>,
        target: UploadTarget,
        size_hint: Option<u64>,
        progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancel: Option<Arc<AtomicBool>>,
        on_created: OnCreated,
        key: [u8; 16],
        nonce: [u8; 8],
    ) -> Result<Self, AppError> {
        let mode = match size_hint {
            Some(size) => Mode::Streaming(ChunkPipeline::start(
                client.clone(),
                size,
                key,
                nonce,
                cancel.clone(),
            )?),
            None => Mode::Spooling(tempfile::tempfile()?),
        };
        Ok(Self {
            client,
            target,
            key,
            nonce,
            mode,
            written: 0,
            progress,
            cancel,
            on_created: Some(on_created),
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// Aborts. The sending thread ends because the sender end goes down, and `p` is not sent.
    fn abort(&mut self) {
        self.mode = Mode::Done;
    }

    /// Sends all the content and turns the completion token into a node with `p`.
    fn finalize(&mut self) -> io::Result<()> {
        let mode = std::mem::replace(&mut self.mode, Mode::Done);
        let pipeline = match mode {
            Mode::Done => return Ok(()),
            Mode::Streaming(pipeline) => pipeline,
            Mode::Spooling(mut file) => {
                let size = file.metadata()?.len();
                let mut pipeline = ChunkPipeline::start(
                    self.client.clone(),
                    size,
                    self.key,
                    self.nonce,
                    self.cancel.clone(),
                )
                .map_err(|e| e.to_io_error(io::ErrorKind::Other))?;
                let reader = &mut file;
                reader.seek(SeekFrom::Start(0))?;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    if self.is_cancelled() {
                        return Err(upload_cancelled());
                    }
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    pipeline.push(&buf[..n])?;
                }
                pipeline
            }
        };
        if self.is_cancelled() {
            return Err(upload_cancelled());
        }
        let (token, meta_mac) = pipeline.finish()?;

        let packed = pack_file_key(&self.key, &self.nonce, &meta_mac);
        let mut wrapped = packed;
        aes_ecb_encrypt(&self.target.master_key, &mut wrapped)
            .map_err(|e| e.to_io_error(io::ErrorKind::Other))?;
        let attributes = encrypt_attributes(&self.key, &json!({ "n": self.target.name }));
        let mut node = json!({
            "h": token,
            "t": 0,
            "a": b64_encode(&attributes),
            "k": b64_encode(&wrapped),
        });
        if let Some(old) = &self.target.overwrite {
            node["ov"] = Value::String(old.clone());
        }
        let created = block_on_async(self.client.put_nodes(&self.target.parent, vec![node], None))
            .and_then(|r| r)
            .map_err(|e| e.to_io_error(io::ErrorKind::Other))?;
        if created.is_empty() {
            return Err(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "MEGA did not return the uploaded node",
            )
            .into_io(io::ErrorKind::Other));
        }
        if let Some(on_created) = self.on_created.take() {
            on_created(&created);
        }
        Ok(())
    }
}

impl Write for MegaWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.is_cancelled() {
            self.abort();
            // `ErrorKind::Interrupted` is not used, because `write_all` treats it as a signal to
            // retry and it would loop forever (the same judgment as the Seafile / S3 writers).
            return Err(upload_cancelled());
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let result = match &mut self.mode {
            Mode::Streaming(pipeline) => pipeline.push(buf),
            Mode::Spooling(file) => file.write_all(buf),
            Mode::Done => Err(ErrorDetail::with_diagnostic(
                "error-detail-unexpected-state",
                "MEGA upload stream already finalized",
            )
            .into_io(io::ErrorKind::Other)),
        };
        if let Err(e) = result {
            self.abort();
            return Err(e);
        }
        self.written += buf.len() as u64;
        if let Some(cb) = &self.progress {
            cb(self.written);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // The common layer calls this after the transfer. It commits and propagates server-side
        // errors.
        let result = self.finalize();
        if result.is_err() {
            self.abort();
        }
        result
    }
}

impl Drop for MegaWriter {
    /// **Drop does not commit. It aborts** (see the module doc).
    fn drop(&mut self) {
        if !matches!(self.mode, Mode::Done) {
            log::debug!("MEGA upload dropped without flush: aborting instead of finalizing");
            self.abort();
        }
    }
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
