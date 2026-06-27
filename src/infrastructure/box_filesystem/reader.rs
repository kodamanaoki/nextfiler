use super::BoxFileSystem;
use super::api::check_box_response;
use crate::domain::error::AppError;
use std::io::{self, Read};
use std::path::Path;
use std::sync::mpsc;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// `GET /files/{id}/content` は `dl.boxcloud.com` の一時 URL へ 302 リダイレクトするが、
/// reqwest の既定ポリシーが追従し（クロスホストのため Authorization は自動的に外れる。
/// リダイレクト先 URL は署名済みで bearer 不要）、最終的にバイト列を取得する。
pub fn open_read(fs: &BoxFileSystem, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = super::api::extract_file_id(path);
    let base_url = fs.base_url.clone();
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
            let url = format!("{}/files/{}/content", base_url, file_id);
            let mut response = match client.get(&url).bearer_auth(&token).send().await {
                Ok(r) => match check_box_response(r, "open_read").await {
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

    Ok(Box::new(BoxStreamingReader::new(rx)))
}

struct BoxStreamingReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl BoxStreamingReader {
    fn new(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl Read for BoxStreamingReader {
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
