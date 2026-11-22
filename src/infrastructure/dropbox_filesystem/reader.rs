use super::DropboxProvider;
use super::models::url_to_api_path;
use super::provider::check_dropbox_response;
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::rest_cloud_filesystem::CloudHttp;
use std::io::Read;
use std::path::Path;

/// Returns a reader that downloads on a background thread and reads through a pipe.
pub fn open_read(
    provider: &DropboxProvider,
    http: &CloudHttp<'_>,
    path: &Path,
) -> Result<Box<dyn Read + Send>, AppError> {
    let api_path = url_to_api_path(&path.to_string_lossy())?;
    let arg = serde_json::json!({ "path": api_path });
    let url = format!("{}/files/download", provider.content_base_url);
    let request = http
        .transfer_client
        .post(&url)
        .bearer_auth(http.token)
        .header("Dropbox-API-Arg", super::header_safe_json(&arg))
        .header("Content-Type", "");

    spawn_streaming_download(request, |r| async move {
        check_dropbox_response(r, "download").await
    })
}
