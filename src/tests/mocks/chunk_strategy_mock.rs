//! [`ChunkUploadStrategy`] のテスト用モック。
//!
//! `ChunkUploader::run` のオーケストレーション（オフセット累積・is_last 判定・
//! キャンセル・ACK・finalize 契約）を HTTP なしで検証するための記録型モック。

use crate::infrastructure::chunk_uploader::ChunkUploadStrategy;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// `upload_chunk` への呼び出し 1 件の記録。
#[derive(Debug, Clone)]
pub struct RecordedChunk {
    pub data: Vec<u8>,
    pub offset: u64,
    pub is_last: bool,
    pub total_size: Option<u64>,
}

/// 呼び出しを記録し、指定回数目で失敗を注入できる [`ChunkUploadStrategy`] 実装。
///
/// `ChunkUploader::run` に move された後もテスト側から検証できるよう、
/// 記録とカウンタは `Arc` ハンドル（[`Self::calls_handle`] /
/// [`Self::finalize_calls_handle`]）で共有する。
pub struct MockChunkStrategy {
    calls: Arc<Mutex<Vec<RecordedChunk>>>,
    /// key = 何回目の `upload_chunk` か（1 始まり）。該当呼び出しで Err を返す。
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

    /// `nth` 回目（1 始まり）の `upload_chunk` で `kind` のエラーを返す。
    pub fn fail_on_call(mut self, nth: usize, kind: std::io::ErrorKind) -> Self {
        self.fail_on.insert(nth, kind);
        self
    }

    /// `finalize` で `kind` のエラーを返す。
    pub fn fail_finalize(mut self, kind: std::io::ErrorKind) -> Self {
        self.finalize_error = Some(kind);
        self
    }

    /// `upload_chunk` 呼び出し記録への共有ハンドル。
    pub fn calls_handle(&self) -> Arc<Mutex<Vec<RecordedChunk>>> {
        Arc::clone(&self.calls)
    }

    /// `finalize` 呼び出し回数への共有ハンドル。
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
