use super::OneDriveFileSystem;
use crate::domain::error::AppError;
use crate::infrastructure::cloud_primitives::spawn_streaming_download;
use crate::infrastructure::graph_api_utils;
use std::io;
use std::path::Path;

/// #57: ストリーミングダウンロード（バックグラウンドスレッド方式）
pub(super) fn open_read(
    fs: &OneDriveFileSystem,
    path: &Path,
) -> Result<Box<dyn std::io::Read + Send>, AppError> {
    let (_, item_path) = OneDriveFileSystem::parse_onedrive_path(path);
    let token = fs.get_token()?;

    let url = if item_path.is_empty() {
        format!("{}/me/drive/root/content", fs.base_url)
    } else {
        format!(
            "{}/me/drive/root:/{}:/content",
            fs.base_url,
            graph_api_utils::encode_item_path_for_api(&item_path)
        )
    };

    let request = fs.client.get(&url).bearer_auth(&token);

    Ok(spawn_streaming_download(request, |r| async move {
        if r.status().is_success() {
            Ok(r)
        } else {
            let err = r
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
            Err(io::Error::other(format!(
                "Failed to download from OneDrive: {}",
                err
            )))
        }
    }))
}
