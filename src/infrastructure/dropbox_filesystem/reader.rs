use super::DropboxFileSystem;
use super::api::check_dropbox_response;
use super::models::url_to_api_path;
use crate::domain::error::AppError;
use std::io::{self, Read};
use std::path::Path;
use std::sync::mpsc;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
pub fn open_read(fs: &DropboxFileSystem, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy());
    let content_base_url = fs.content_base_url.clone();
    let token = fs.get_token()?;
    let client = fs.client.clone();

    let (tx, rx) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(io::Error::other(format!("tokio build error: {}", e))));
                return;
            }
        };

        rt.block_on(async move {
            let arg = serde_json::json!({ "path": api_path });
            let url = format!("{}/files/download", content_base_url);
            let mut response = match client
                .post(&url)
                .bearer_auth(&token)
                .header("Dropbox-API-Arg", super::header_safe_json(&arg))
                .header("Content-Type", "")
                .send()
                .await
            {
                Ok(r) => match check_dropbox_response(r, "download").await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(e.to_string())));
                        return;
                    }
                },
                Err(e) => {
                    let _ = tx.send(Err(io::Error::other(e.to_string())));
                    return;
                }
            };

            loop {
                match response.chunk().await {
                    Ok(Some(bytes)) => {
                        if tx.send(Ok(bytes.to_vec())).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(e)));
                        break;
                    }
                }
            }
        });
    });

    Ok(Box::new(DropboxStreamingReader::new(rx)))
}

struct DropboxStreamingReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl DropboxStreamingReader {
    fn new(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl Read for DropboxStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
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
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // チャンネル終了 = EOF
            }
        }
    }
}
