use super::DropboxFileSystem;
use super::api::check_dropbox_response;
use super::models::url_to_api_path;
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use std::io::{self, Read};
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
pub fn open_read(fs: &DropboxFileSystem, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy());
    let token = fs.get_token()?;
    let arg = serde_json::json!({ "path": api_path });
    let url = format!("{}/files/download", fs.content_base_url);
    let request = fs
        .client
        .post(&url)
        .bearer_auth(&token)
        .header("Dropbox-API-Arg", super::header_safe_json(&arg))
        .header("Content-Type", "");

    Ok(spawn_streaming_download(request, |r| async move {
        check_dropbox_response(r, "download")
            .await
            .map_err(|e| io::Error::other(e.to_string()))
    }))
}
