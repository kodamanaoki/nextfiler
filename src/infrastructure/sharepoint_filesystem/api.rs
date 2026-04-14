use super::SharePointFileSystem;
use super::models::{GraphItem, GraphMonitorResponse, GraphResponse};
use super::sharing;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::graph_api_utils;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

pub(super) async fn exists_async(fs: &SharePointFileSystem, path: &Path) -> Result<bool, AppError> {
    let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
    if drive_id_or_name.is_empty() {
        return Ok(false);
    }

    let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;

    let token = fs.get_token()?;
    let url = if item_path.is_empty() {
        format!("{}/drives/{}/root", fs.base_url, drive_id)
    } else {
        format!(
            "{}/drives/{}/root:/{}",
            fs.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path)
        )
    };

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Graph API error: {}",
            err_body
        )));
    }

    Ok(true)
}

pub(super) async fn get_item_async(
    fs: &SharePointFileSystem,
    path: &Path,
) -> Result<FileItem, AppError> {
    let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
    if drive_id_or_name.is_empty() {
        return Err(AppError::PathNotFound(path.display().to_string()));
    }

    let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;

    let token = fs.get_token()?;
    let url = if item_path.is_empty() {
        format!("{}/drives/{}/root", fs.base_url, drive_id)
    } else {
        format!(
            "{}/drives/{}/root:/{}",
            fs.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path)
        )
    };

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::PathNotFound(path.display().to_string()));
    }

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Graph API error: {}",
            err_body
        )));
    }

    let gi: GraphItem = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    let file_type = if gi.folder.is_some() {
        FileType::Directory
    } else {
        FileType::File
    };

    let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
        .ok()
        .map(SystemTime::from);

    let full_item_path = if item_path.is_empty() {
        gi.name.clone()
    } else {
        format!("{}/{}", item_path, gi.name)
    };
    Ok(FileItem::new(
        gi.name,
        PathBuf::from(VirtualPath::build_sharepoint_url(
            &site_url,
            &drive_id_or_name,
            &full_item_path,
        )),
        file_type,
        gi.size,
        last_modified,
        0,
    ))
}

pub(super) async fn create_dir_async(
    fs: &SharePointFileSystem,
    parent_path: &Path,
    name: &str,
) -> Result<(), AppError> {
    let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(parent_path);
    let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;
    let token = fs.get_token()?;

    let url = if item_path.is_empty() {
        format!("{}/drives/{}/root/children", fs.base_url, drive_id)
    } else {
        format!(
            "{}/drives/{}/root:/{}:/children",
            fs.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path)
        )
    };

    let body = serde_json::json!({
        "name": name,
        "folder": {},
        "@microsoft.graph.conflictBehavior": "fail"
    });

    let response = fs
        .client
        .post(&url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to create directory: {}",
            err_body
        )));
    }

    Ok(())
}

pub(super) async fn create_file_async(
    fs: &SharePointFileSystem,
    parent_path: &Path,
    name: &str,
) -> Result<PathBuf, AppError> {
    let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(parent_path);
    let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;
    let token = fs.get_token()?;

    let encoded_name = urlencoding::encode(name).into_owned();
    let url = if item_path.is_empty() {
        format!(
            "{}/drives/{}/root:/{}:/content",
            fs.base_url, drive_id, encoded_name
        )
    } else {
        format!(
            "{}/drives/{}/root:/{}/{}:/content",
            fs.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path),
            encoded_name
        )
    };

    let response = fs
        .client
        .put(&url)
        .bearer_auth(token)
        .body(vec![]) // 空ファイル
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to create file: {}",
            err_body
        )));
    }

    let full_item_path = if item_path.is_empty() {
        name.to_string()
    } else {
        format!("{}/{}", item_path, name)
    };
    Ok(PathBuf::from(VirtualPath::build_sharepoint_url(
        &site_url,
        &drive_id_or_name,
        &full_item_path,
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn copy_item_async(
    fs: &SharePointFileSystem,
    src: &Path,
    dest_parent: &Path,
    new_name: Option<&str>,
    progress_callback: Option<&(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    total_items: usize,
    item_index: usize,
) -> Result<(), AppError> {
    let item_name = src
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    // Fix B: 操作開始前に 0% を通知してダイアログを早期生成させる
    if let Some(callback) = progress_callback {
        callback(crate::domain::file_system::ProgressInfo {
            total_items,
            processed_items: item_index,
            total_bytes: 100,
            processed_bytes: 0,
            current_item_name: item_name.clone(),
        });
    }

    let (src_site_url, src_drive_id_or_name, src_item_path) = sharing::parse_drive_path(src);
    let (dest_site_url, dest_drive_id_or_name, dest_item_path) =
        sharing::parse_drive_path(dest_parent);

    let src_drive_id =
        sharing::resolve_drive_id_cached(fs, &src_site_url, &src_drive_id_or_name).await?;
    let dest_drive_id =
        sharing::resolve_drive_id_cached(fs, &dest_site_url, &dest_drive_id_or_name).await?;

    if src_drive_id != dest_drive_id {
        return Err(AppError::SharePointError(
            "Cross-drive copy is not supported".to_string(),
        ));
    }

    let token = fs.get_token()?;
    // conflictBehavior はリクエストボディではなく URL クエリパラメータとして渡す必要がある。
    // ボディに含めると SharePoint が無視してデフォルト (fail) が適用され nameAlreadyExists になる。
    // 参考: https://github.com/OneDrive/onedrive-api-docs/issues/981
    let url = format!(
        "{}/drives/{}/root:/{}:/copy?@microsoft.graph.conflictBehavior=replace",
        fs.base_url,
        src_drive_id,
        graph_api_utils::encode_item_path_for_api(&src_item_path)
    );

    let dest_item_id = sharing::resolve_item_id(fs, &dest_drive_id, &dest_item_path).await?;

    let mut body = serde_json::json!({
        "parentReference": { "driveId": dest_drive_id, "id": dest_item_id }
    });
    if let Some(name) = new_name {
        body["name"] = serde_json::json!(name);
    }

    let response = fs
        .client
        .post(&url)
        .bearer_auth(token.clone())
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to copy item: {}",
            err_body
        )));
    }

    // Monitor progress if 202 Accepted and Location header is present
    #[allow(clippy::collapsible_if)]
    if response.status() == reqwest::StatusCode::ACCEPTED {
        if let Some(location_url) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|h| h.to_str().ok())
        {
            let mut first_poll = true;
            loop {
                // Check for cancellation
                if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                // 初回はすぐポーリング、2回目以降は待機（速く完了するコピーの進捗を捕捉するため）
                if first_poll {
                    first_poll = false;
                } else {
                    tokio::time::sleep(Duration::from_millis(1500)).await;

                    // Check for cancellation again after sleep
                    if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                        return Err(AppError::OperationCancelled);
                    }
                }

                let monitor_response = fs
                    .client
                    .get(location_url)
                    .send()
                    .await
                    .map_err(|e| AppError::SharePointError(e.to_string()))?;

                if !monitor_response.status().is_success() {
                    let err_body = monitor_response.text().await.unwrap_or_default();
                    return Err(AppError::SharePointError(format!(
                        "Monitor polling failed: {}",
                        err_body
                    )));
                }

                let monitor_data: GraphMonitorResponse = monitor_response
                    .json()
                    .await
                    .map_err(|e| AppError::SharePointError(e.to_string()))?;

                let is_completed = if let Some(status) = monitor_data.status.as_deref() {
                    if status == "failed" {
                        return Err(AppError::SharePointError(format!(
                            "Copy job failed: {:?}",
                            monitor_data.error
                        )));
                    }
                    status == "completed"
                } else {
                    false
                };

                if let Some(callback) = progress_callback {
                    // Graph API の監視レスポンスには実バイト数が含まれないため、
                    // total_bytes=100 を固定スケールとして使い、processed_bytes に
                    // percentage_complete (0〜100) の値をマップする百分率代用方式。
                    let mut progress = crate::domain::file_system::ProgressInfo {
                        total_items,
                        processed_items: if is_completed {
                            item_index + 1
                        } else {
                            item_index
                        },
                        total_bytes: 100, // 固定スケール（実バイト数ではなく百分率の分母）
                        processed_bytes: 0,
                        current_item_name: item_name.clone(),
                    };
                    if let Some(percent) = monitor_data.percentage_complete {
                        progress.processed_bytes = percent.round() as u64; // 0〜100 の百分率
                    }
                    if is_completed {
                        progress.processed_bytes = 100;
                    }
                    callback(progress);
                }

                if is_completed {
                    break;
                }
            }
        }
    } else {
        // 即時完了 (200/201) の場合も百分率代用で total_bytes=100, processed_bytes=100 を返す。
        // Graph API がバイト転送情報を提供しないため、ポーリングブランチと同じスケールを維持する。
        if let Some(callback) = progress_callback {
            let progress = crate::domain::file_system::ProgressInfo {
                total_items,
                processed_items: item_index + 1,
                total_bytes: 100, // 固定スケール（実バイト数ではなく百分率の分母）
                processed_bytes: 100, // 完了 = 100%
                current_item_name: item_name.clone(),
            };
            callback(progress);
        }
    }

    Ok(())
}

pub(super) async fn move_item_async(
    fs: &SharePointFileSystem,
    src: &Path,
    dest_parent: &Path,
) -> Result<(), AppError> {
    let (src_site_url, src_drive_id_or_name, src_item_path) = sharing::parse_drive_path(src);
    let (dest_site_url, dest_drive_id_or_name, dest_item_path) =
        sharing::parse_drive_path(dest_parent);

    let src_drive_id =
        sharing::resolve_drive_id_cached(fs, &src_site_url, &src_drive_id_or_name).await?;
    let dest_drive_id =
        sharing::resolve_drive_id_cached(fs, &dest_site_url, &dest_drive_id_or_name).await?;

    if src_drive_id != dest_drive_id {
        return Err(AppError::SharePointError(
            "Cross-drive move is not supported".to_string(),
        ));
    }

    let token = fs.get_token()?;
    let url = format!(
        "{}/drives/{}/root:/{}",
        fs.base_url,
        src_drive_id,
        graph_api_utils::encode_item_path_for_api(&src_item_path)
    );

    let dest_item_id = sharing::resolve_item_id(fs, &dest_drive_id, &dest_item_path).await?;

    let body = serde_json::json!({
        "parentReference": { "driveId": dest_drive_id, "id": dest_item_id }
    });

    let response = fs
        .client
        .patch(&url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Failed to move item: {}",
            err_body
        )));
    }

    Ok(())
}

pub(super) async fn list_directory_async(
    fs: &SharePointFileSystem,
    path: &Path,
) -> Result<Vec<FileItem>, AppError> {
    log::debug!("[SharePoint::list_directory_async] path: {:?}", path);
    let url_str = path.to_string_lossy();
    if sharing::is_sharing_url(url_str.as_ref()) {
        return sharing::list_sharing_url_async(fs, url_str.as_ref()).await;
    }
    let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
    log::debug!(
        "[SharePoint::list_directory_async] site_url={:?}, drive_id_or_name={:?}, item_path={:?}",
        site_url,
        drive_id_or_name,
        item_path
    );
    let drive_id = sharing::resolve_drive_id_cached(fs, &site_url, &drive_id_or_name).await?;
    let token = fs.get_token()?;

    let url = if item_path.is_empty() {
        format!("{}/drives/{}/root/children", fs.base_url, drive_id)
    } else {
        format!(
            "{}/drives/{}/root:/{}:/children",
            fs.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path)
        )
    };

    let response = fs
        .client
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    if !response.status().is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(AppError::SharePointError(format!(
            "Graph API error: {}",
            err_body
        )));
    }

    let json: GraphResponse<GraphItem> = response
        .json()
        .await
        .map_err(|e| AppError::SharePointError(e.to_string()))?;

    let mut items = Vec::new();

    // ライブラリルート以外の場合、".." 親フォルダーアイテムを先頭に追加
    if !item_path.is_empty() {
        let parent_item_path = match item_path.rfind('/') {
            Some(pos) => item_path[..pos].to_string(),
            None => String::new(),
        };
        let parent_virtual_path =
            VirtualPath::build_sharepoint_url(&site_url, &drive_id_or_name, &parent_item_path);
        items.push(FileItem::new(
            "..".to_string(),
            PathBuf::from(parent_virtual_path),
            FileType::ParentDir,
            0,
            None,
            0,
        ));
    }

    for gi in json.value {
        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        // last_modified のパース (ISO 8601)
        let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
            .ok()
            .map(SystemTime::from);

        let new_item_path = if item_path.is_empty() {
            gi.name.clone()
        } else {
            format!("{}/{}", item_path, gi.name)
        };

        items.push(FileItem::new(
            gi.name,
            PathBuf::from(VirtualPath::build_sharepoint_url(
                &site_url,
                &drive_id_or_name,
                &new_item_path,
            )),
            file_type,
            gi.size,
            last_modified,
            0, // attributes
        ));
    }

    Ok(items)
}
