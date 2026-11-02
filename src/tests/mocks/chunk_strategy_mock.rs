//! A test mock of [`ChunkUploadStrategy`].
//!
//! A recording mock for verifying the orchestration of `ChunkUploader::run` (offset
//! accumulation, the is_last decision, cancellation, ACK and the finalize contract) without
//! HTTP.

use crate::infrastructure::chunk_uploader::ChunkUploadStrategy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The record of one call to `upload_chunk`.
#[derive(Debug, Clone)]
pub struct RecordedChunk {
    pub data: Vec<u8>,
    pub offset: u64,
    pub is_last: bool,
    pub total_size: Option<u64>,
}

/// A [`ChunkUploadStrategy`] implementation that records the calls and can inject a failure at
/// a given call count.
///
/// So that the test side can still verify after the mock is moved into `ChunkUploader::run`,
/// the records and the counter are shared through `Arc` handles ([`Self::calls_handle`] /
/// [`Self::finalize_calls_handle`]).
pub struct MockChunkStrategy {
    calls: Arc<Mutex<Vec<RecordedChunk>>>,
    /// key = which `upload_chunk` call it is (1-based). That call returns an Err.
    fail_on: HashMap<usize, std::io::ErrorKind>,
    finalize_error: Option<std::io::ErrorKind>,
    finalize_calls: Arc<AtomicUsize>,
}

impl Default for MockChunkStrategy {
    fn default() -> Self {
        Self::new()
    }
}

impl MockChunkStrategy {
    pub fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            fail_on: HashMap::new(),
            finalize_error: None,
            finalize_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Returns an error of `kind` on the `nth` (1-based) `upload_chunk` call.
    pub fn fail_on_call(mut self, nth: usize, kind: std::io::ErrorKind) -> Self {
        self.fail_on.insert(nth, kind);
        self
    }

    /// Returns an error of `kind` from `finalize`.
    pub fn fail_finalize(mut self, kind: std::io::ErrorKind) -> Self {
        self.finalize_error = Some(kind);
        self
    }

    /// A shared handle to the `upload_chunk` call records.
    pub fn calls_handle(&self) -> Arc<Mutex<Vec<RecordedChunk>>> {
        Arc::clone(&self.calls)
    }

    /// A shared handle to the number of `finalize` calls.
    pub fn finalize_calls_handle(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.finalize_calls)
    }
}

impl ChunkUploadStrategy for MockChunkStrategy {
    async fn upload_chunk(
        &self,
        chunk: &[u8],
        offset: u64,
        is_last: bool,
        total_size: Option<u64>,
    ) -> std::io::Result<()> {
        let call_index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(RecordedChunk {
                data: chunk.to_vec(),
                offset,
                is_last,
                total_size,
            });
            calls.len()
        };
        if let Some(kind) = self.fail_on.get(&call_index) {
            return Err(std::io::Error::new(
                *kind,
                format!("mock failure on call {}", call_index),
            ));
        }
        Ok(())
    }

    async fn finalize(&self) -> std::io::Result<()> {
        self.finalize_calls.fetch_add(1, Ordering::SeqCst);
        match self.finalize_error {
            Some(kind) => Err(std::io::Error::new(kind, "mock finalize failure")),
            None => Ok(()),
        }
    }
}
