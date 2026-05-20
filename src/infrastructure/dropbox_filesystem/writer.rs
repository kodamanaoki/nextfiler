use super::DropboxFileSystem;
use super::api::check_dropbox_response;
use super::models::url_to_api_path;
use crate::domain::error::AppError;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `open_write` で返す Writer。バッファにデータを蓄積し、`drop` 時にアップロードする。
pub fn open_write(
    fs: &DropboxFileSystem,
    path: &Path,
    _size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    _cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy());
    let token = fs.get_token()?;
    let client = fs.client.clone();
    let content_base_url = fs.content_base_url.clone();

    Ok(Box::new(DropboxWriter {
        api_path,
        token,
        client,
        content_base_url,
        buf: Vec::new(),
        progress_callback,
    }))
}

struct DropboxWriter {
    api_path: String,
    token: String,
    client: reqwest::Client,
    content_base_url: String,
    buf: Vec<u8>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl Write for DropboxWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.buf);
        let total = data.len() as u64;
        let api_path = self.api_path.clone();
        let token = self.token.clone();
        let client = self.client.clone();
        let content_base_url = self.content_base_url.clone();
        let progress_callback = self.progress_callback.clone();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io::Error::other)?;

        rt.block_on(async move {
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
                .header("Dropbox-API-Arg", arg.to_string())
                .header("Content-Type", "application/octet-stream")
                .body(data)
                .send()
                .await
                .map_err(io::Error::other)?;
            check_dropbox_response(resp, "upload")
                .await
                .map_err(io::Error::other)?;
            if let Some(cb) = progress_callback {
                cb(total);
            }
            Ok(())
        })
    }
}

impl Drop for DropboxWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
