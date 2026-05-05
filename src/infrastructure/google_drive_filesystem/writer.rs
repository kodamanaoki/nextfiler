use super::GoogleDriveFileSystem;
use super::api::check_drive_response;
use crate::domain::error::AppError;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `open_write` で返す Writer。バッファにデータを蓄積し、`drop` 時にアップロードする。
pub fn open_write(
    fs: &GoogleDriveFileSystem,
    path: &Path,
    _size_hint: Option<u64>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    _cancellation_token: Option<Arc<AtomicBool>>,
) -> Result<Box<dyn Write + Send>, AppError> {
    let file_id = path.to_string_lossy().to_string();
    let token = fs.get_token()?;
    let client = fs.client.clone();
    let base_url = fs.base_url.clone();

    Ok(Box::new(DriveWriter {
        file_id,
        token,
        client,
        base_url,
        buf: Vec::new(),
        progress_callback,
    }))
}

struct DriveWriter {
    file_id: String,
    token: String,
    client: reqwest::Client,
    base_url: String,
    buf: Vec<u8>,
    progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl Write for DriveWriter {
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
        let file_id = self.file_id.clone();
        let token = self.token.clone();
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let progress_callback = self.progress_callback.clone();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

        rt.block_on(async move {
            let url = format!(
                "{}/upload/drive/v3/files/{}?uploadType=media",
                base_url.replace("/drive/v3", ""),
                file_id
            );
            let resp = client
                .patch(&url)
                .bearer_auth(&token)
                .body(data)
                .send()
                .await
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
            check_drive_response(resp, "upload")
                .await
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
            if let Some(cb) = progress_callback {
                cb(total);
            }
            Ok(())
        })
    }
}

impl Drop for DriveWriter {
    fn drop(&mut self) {
        // flush() が呼ばれていれば buf は空。未呼び出し時のベストエフォート。
        let _ = self.flush();
    }
}
