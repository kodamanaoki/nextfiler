use super::provider::{check_drive_response, extract_file_id};
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::{self, Read};
use std::path::Path;

/// バックグラウンドスレッドでダウンロードしながらパイプで読み取るリーダーを返す。
///
/// `GET /files/{id}?alt=media` でファイル本体を取得する（#752 の共通 `open_read` 収束）。
pub fn open_read(http: &CloudHttp<'_>, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
    let file_id = extract_file_id(path);
    let url = format!("{}/files/{}?alt=media", http.base_url, file_id);
    let request = http.client.get(&url).bearer_auth(http.token);

    Ok(spawn_streaming_download(request, |r| async move {
        check_drive_response(r, "open_read")
            .await
            .map_err(|e| io::Error::other(e.to_string()))
    }))
}
