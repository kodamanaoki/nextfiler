use super::GoogleDriveFileSystem;
use super::api::check_drive_response;
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use std::io::{self, Read};
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
pub fn open_read(
    fs: &GoogleDriveFileSystem,
    path: &Path,
) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = super::api::extract_file_id(path);
    let token = fs.get_token()?;
    let url = format!("{}/files/{}?alt=media", fs.base_url, file_id);
    let request = fs.client.get(&url).bearer_auth(&token);

    Ok(spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read")
            .await
            .map_err(|e| io::Error::other(e.to_string()))
    }))
}
