use crate::infrastructure::chunk_uploader::UploadChunk;
use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;

/// Graph 双子共通のアップロードライター。4 MB 以下はバックグラウンド一括 PUT、
/// 4 MB 超はアップロードセッションへチャンク送信し ACK でバックプレッシャーをかける。
pub enum GraphUploadMode {
    /// 4 MB 以下: バッファリングして flush 時にバックグラウンドタスクへ一括送信。
    SimplePut {
        buffer: Vec<u8>,
        /// flush 時にバッファ全体を一度だけ送信する oneshot チャンネル。
        /// 初回 flush 後は None になる。None の状態で write() するとエラー。
        tx: Option<tokio::sync::oneshot::Sender<Vec<u8>>>,
        /// バックグラウンドタスクの PUT 結果を受け取る。
        /// 初回 flush 後は None になり、以降の flush() は Ok(()) を即座に返す。
        result_rx: Option<std::sync::mpsc::Receiver<std::io::Result<()>>>,
        /// Tokio コンテキストがなかった場合に生成したランタイム（タスク完了まで保持）
        _runtime: Option<tokio::runtime::Runtime>,
    },
    /// 4 MB 超: バックグラウンドタスクへチャンク送信し ACK でバックプレッシャーをかける。
    UploadSession {
        /// `SESSION_CHUNK_SIZE` を **超える** まで溜める。最終チャンクは常にここに残り、
        /// `flush()` が `is_last = true` で送る（#1553）。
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
                // flush() 後は送信経路がないためエラーを返す。
                if tx.is_none() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "Cannot write to GraphWriter after flush",
                    ));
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
                // 厳密大なりで切り出すため、バッファには常に 1..=SESSION_CHUNK_SIZE バイトが
                // 残る。ここから送るチャンクは末尾ではあり得ない（#1553）。
                while chunk_buf.len() > SESSION_CHUNK_SIZE {
                    let data: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender
                            .blocking_send(UploadChunk {
                                data,
                                is_last: false,
                            })
                            .map_err(|e| {
                                std::io::Error::other(format!(
                                    "Upload task terminated unexpectedly: {}",
                                    e
                                ))
                            })?;
                        // ACK が切れた＝バックグラウンドが先に終了した。切断そのものは症状
                        // なので、残された本当の失敗理由（HTTP ステータス等）を返す。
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
                // 初回 flush 後は result_rx が None になるため即座に Ok(()) を返す（冪等）。
                let Some(rx) = result_rx.take() else {
                    return Ok(());
                };
                let bytes = std::mem::take(buffer);
                // sender を消費してバックグラウンドタスクへバッファを送信する。
                // bytes が空でも送信してタスクを正常終了させる。
                if let Some(sender) = tx.take() {
                    let _ = sender.send(bytes);
                }
                rx.recv().map_err(|e| {
                    std::io::Error::other(format!("Upload task did not return a result: {}", e))
                })?
            }
            GraphUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                // 取り置いた残りが最終チャンク。終端は `is_last` として同じメッセージに
                // 載せる（Sender の drop で推測させない。#1553）。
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
                            std::io::Error::other(format!(
                                "Upload task terminated unexpectedly: {}",
                                e
                            ))
                        })?;
                }
                *tx = None;
                result_rx.recv().map_err(|e| {
                    std::io::Error::other(format!("Upload task did not return a result: {}", e))
                })?
            }
        }
    }
}
