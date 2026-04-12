use super::upload;
use crate::application::auth_service::AuthService;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::upload_config::SESSION_CHUNK_SIZE;
use std::sync::Arc;

pub(super) enum OneDriveUploadMode {
    /// 4 MB 以下: バッファリングして flush 時に一括 PUT
    SimplePut {
        buffer: Vec<u8>,
        url: String,
        auth_service: Arc<AuthService>,
        client: reqwest::Client,
    },
    /// 4 MB 超: バックグラウンドタスクへチャンク送信し ACK でバックプレッシャーをかける
    UploadSession {
        chunk_buf: Vec<u8>,
        tx: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        ack_rx: std::sync::mpsc::Receiver<()>,
        result_rx: std::sync::mpsc::Receiver<std::io::Result<()>>,
        _runtime: Option<tokio::runtime::Runtime>,
    },
}

pub struct OneDriveWriter {
    pub(super) mode: OneDriveUploadMode,
}

impl std::io::Write for OneDriveWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match &mut self.mode {
            OneDriveUploadMode::SimplePut { buffer, .. } => {
                buffer.extend_from_slice(buf);
                Ok(buf.len())
            }
            OneDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                ack_rx,
                ..
            } => {
                chunk_buf.extend_from_slice(buf);
                while chunk_buf.len() >= SESSION_CHUNK_SIZE {
                    let chunk: Vec<u8> = chunk_buf.drain(..SESSION_CHUNK_SIZE).collect();
                    if let Some(sender) = tx.as_ref() {
                        sender.blocking_send(chunk).map_err(|e| {
                            std::io::Error::other(format!(
                                "Upload task terminated unexpectedly: {}",
                                e
                            ))
                        })?;
                        ack_rx.recv().map_err(|e| {
                            std::io::Error::other(format!(
                                "Upload chunk failed or was cancelled: {}",
                                e
                            ))
                        })?;
                    }
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.mode {
            OneDriveUploadMode::SimplePut {
                buffer,
                url,
                auth_service,
                client,
            } => {
                if buffer.is_empty() {
                    return Ok(());
                }
                let bytes = std::mem::take(buffer);
                let auth_service = auth_service.clone();
                let client = client.clone();
                let url = url.clone();
                block_on_async(async move {
                    let token = auth_service
                        .get_access_token()
                        .map_err(|e| std::io::Error::other(e.to_string()))?;
                    upload::do_simple_put(&client, &token, &url, bytes).await
                })
            }
            OneDriveUploadMode::UploadSession {
                chunk_buf,
                tx,
                result_rx,
                ..
            } => {
                let remaining = std::mem::take(chunk_buf);
                if !remaining.is_empty()
                    && let Some(sender) = tx.as_ref()
                {
                    sender.blocking_send(remaining).map_err(|e| {
                        std::io::Error::other(format!("Upload task terminated unexpectedly: {}", e))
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
