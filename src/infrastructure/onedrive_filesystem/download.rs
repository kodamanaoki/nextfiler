use super::{OneDriveFileSystem, reader::OneDriveStreamingReader};
use crate::domain::error::AppError;
use crate::infrastructure::graph_api_utils;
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

    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
    let client = fs.client.clone();

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(Err(std::io::Error::other(format!(
                    "Failed to build Tokio runtime for OneDrive download: {}",
                    e
                ))));
                return;
            }
        };

        rt.block_on(async move {
            let mut response = match client.get(&url).bearer_auth(&token).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    let err = r
                        .text()
                        .await
                        .unwrap_or_else(|e| format!("(failed to read response body: {})", e));
                    let _ = tx.send(Err(std::io::Error::other(format!(
                        "Failed to download from OneDrive: {}",
                        err
                    ))));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(e)));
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
                        let _ = tx.send(Err(std::io::Error::other(e)));
                        break;
                    }
                }
            }
        });
    });

    Ok(Box::new(OneDriveStreamingReader::new(rx)) as Box<dyn std::io::Read + Send>)
}
