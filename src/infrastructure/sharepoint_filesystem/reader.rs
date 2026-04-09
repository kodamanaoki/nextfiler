/// A synchronous `Read` implementation that streams a SharePoint file download
/// from a background thread.  The background thread owns a single-threaded
/// Tokio runtime and feeds byte chunks through a bounded channel; `read()`
/// blocks on the receiving end, so callers (e.g. `cross_fs_copy_items`) see
/// real network latency between each chunk and can report accurate progress.
pub(super) struct SharePointStreamingReader {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    /// Bytes that arrived in the last chunk but haven't been consumed yet.
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl SharePointStreamingReader {
    pub(super) fn new(rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl std::io::Read for SharePointStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            // Drain the current pending chunk first.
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

            // Need the next chunk from the download thread.
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // Channel closed — background thread finished (EOF).
            }
        }
    }
}
