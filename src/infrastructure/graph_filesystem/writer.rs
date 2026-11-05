use crate::domain::error::ErrorDetail;
use crate::infrastructure::chunk_uploader::UploadChunk;
use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;

/// The upload writer shared by the Graph twins. Files of 4 MB or less are PUT in one go in the
/// background; files over 4 MB are sent in chunks to an upload session, with backpressure applied
/// through the ACK.
pub enum GraphUploadMode {
    /// 4 MB or less: buffered, and on flush sent in one go to the background task.
    SimplePut {
        buffer: Vec<u8>,
        /// A oneshot channel that sends the whole buffer exactly once on flush.
        /// It becomes None after the first flush. Calling write() while it is None is an error.
        tx: Option<tokio::sync::oneshot::Sender<Vec<u8>>>,
        /// Receives the PUT result of the background task.
        /// It becomes None after the first flush, and later flush() calls return Ok(())
        /// immediately.
        result_rx: Option<std::sync::mpsc::Receiver<std::io::Result<()>>>,
        /// The runtime created when there was no Tokio context (kept until the task completes)
        _runtime: Option<tokio::runtime::Runtime>,
    },
    /// Over 4 MB: sent in chunks to the background task, with backpressure applied through the ACK.
    UploadSession {
        /// Accumulates until it **exceeds** `SESSION_CHUNK_SIZE`. The final chunk always stays
        /// here, and `flush()` sends it with `is_last = true` (#1553).
        chunk_buf: Vec<u8>,
        tx: Option<tokio::sync::mpsc::Sender<UploadChunk>>,
        ack_rx: std::sync::mpsc::Receiver<()>,
        result_rx: std::sync::mpsc::Receiver<std::io::Result<()>>,
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

pub struct GraphWriter {
    pub(crate) mode: GraphUploadMode,
}

impl std::io::Write for GraphWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.mode {
            GraphUploadMode::SimplePut { buffer, tx, .. } => {
                // After flush() there is no send route, so an error is returned.
                if tx.is_none() {
                    return Err(ErrorDetail::with_diagnostic(
                        "error-detail-unexpected-state",
                        "write after flush",
                    )
                    .into_io(std::io::ErrorKind::BrokenPipe));
                }
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            GraphUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                result_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                // Chunks are cut out with a strict greater-than, so the buffer always keeps
                // 1..=SESSION_CHUNK_SIZE bytes. A chunk sent from here can never be the last
                // one (#1553).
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
                                    format!("task terminated: {e}"),
                                )
                                .into_io(std::io::ErrorKind::Other)
                            })?;
                        // The ACK was cut off, i.e. the background finished first. The
                        // disconnection itself is only a symptom, so the real reason for the
                        // failure that was left behind (HTTP status, etc.) is returned.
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

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.mode {
            GraphUploadMode::SimplePut {
                buffer,
                tx,
                result_rx,
                ..
            } => {
                // After the first flush result_rx is None, so Ok(()) is returned immediately
                // (idempotent).
                let Some(rx) = result_rx.take() else {
                    return Ok(());
                };
                let bytes = std::mem::take(buffer);
                // Consume the sender and send the buffer to the background task.
                // Even if bytes is empty it is sent, so that the task ends normally.
                if let Some(sender) = tx.take() {
                    let _ = sender.send(bytes);
                }
                rx.recv().map_err(|e| {
                    ErrorDetail::with_diagnostic(
                        "error-detail-upload-interrupted",
                        format!("no result: {e}"),
                    )
                    .into_io(std::io::ErrorKind::Other)
                })?
            }
            GraphUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // What was held back is the final chunk. The end is carried in the same message
                // as `is_last` (it is not left to be inferred from the Sender being dropped.
                // #1553).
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
                                format!("task terminated: {e}"),
                            )
                            .into_io(std::io::ErrorKind::Other)
                        })?;
                }
                *tx = None;
                result_rx.recv().map_err(|e| {
                    ErrorDetail::with_diagnostic(
                        "error-detail-upload-interrupted",
                        format!("no result: {e}"),
                    )
                    .into_io(std::io::ErrorKind::Other)
                })?
            }
        }
    }
}
