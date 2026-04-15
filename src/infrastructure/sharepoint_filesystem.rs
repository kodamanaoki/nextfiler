use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, WritableFileSystem};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::graph_api_utils;
use crate::infrastructure::upload_config::SIMPLE_UPLOAD_LIMIT;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

pub mod api;
pub mod models;
pub mod reader;
pub mod sharing;
pub mod writer;

#[cfg(test)]
#[path = "sharepoint_filesystem/tests.rs"]
mod tests;

pub struct SharePointFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    drive_id_cache: RwLock<HashMap<(String, String), String>>,
    /// 共有リンク URL → 解決済み folder_web_url のキャッシュ
    sharing_url_cache: RwLock<HashMap<String, String>>,
    base_url: String,
}

impl SharePointFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_id_cache: RwLock::new(HashMap::new()),
            sharing_url_cache: RwLock::new(HashMap::new()),
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
        }
    }

    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        api::exists_async(self, path).await
    }

    async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        api::get_item_async(self, path).await
    }

    async fn create_dir_async(&self, parent_path: &Path, name: &str) -> Result<(), AppError> {
        api::create_dir_async(self, parent_path, name).await
    }

    async fn create_file_async(&self, parent_path: &Path, name: &str) -> Result<PathBuf, AppError> {
        api::create_file_async(self, parent_path, name).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_item_async(
        &self,
        src: &Path,
        dest_parent: &Path,
        new_name: Option<&str>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        total_items: usize,
        item_index: usize,
    ) -> Result<(), AppError> {
        api::copy_item_async(
            self,
            src,
            dest_parent,
            new_name,
            progress_callback,
            cancellation_token,
            total_items,
            item_index,
        )
        .await
    }

    async fn move_item_async(&self, src: &Path, dest_parent: &Path) -> Result<(), AppError> {
        api::move_item_async(self, src, dest_parent).await
    }

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        api::list_directory_async(self, path).await
    }
}

impl FileSystem for SharePointFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_directory_async(path))?
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.exists_async(path))
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        // SP-004 で対応予定。本タスクでの site_id 対応見送りに伴い、引き続き空ベクタを返す
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        // Resolve metadata (drive ID, token) synchronously — these are cheap
        // cached lookups — then hand off the actual HTTP streaming to a
        // background thread so that `cross_fs_copy_items` sees real per-chunk
        // latency and can report meaningful progress.
        let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
        let drive_id = block_on_async(async {
            sharing::resolve_drive_id_cached(self, &site_url, &drive_id_or_name).await
        })
        .and_then(|r| r)?;
        let token = self.get_token()?;

        let url = format!(
            "{}/drives/{}/root:/{}:/content",
            self.base_url,
            drive_id,
            graph_api_utils::encode_item_path_for_api(&item_path)
        );

        // Bounded channel: at most 4 in-flight chunks to cap memory usage while
        // keeping the downloader one step ahead of the writer.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
        let client = self.client.clone();

        std::thread::spawn(move || {
            // Each spawned thread gets its own single-threaded Tokio runtime so
            // we never need to worry about whether a runtime is already active.
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(format!(
                        "Failed to build Tokio runtime for SharePoint download: {}",
                        e
                    ))));
                    return;
                }
            };

            rt.block_on(async move {
                let mut response = match client.get(&url).bearer_auth(&token).send().await {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        let err = r.text().await.unwrap_or_default();
                        let _ = tx.send(Err(std::io::Error::other(format!(
                            "Failed to download from SharePoint: {}",
                            err
                        ))));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(Err(std::io::Error::other(e)));
                        return;
                    }
                };

                // Stream response body in network-sized chunks.  `chunk()` does
                // not require the `stream` reqwest feature.
                loop {
                    match response.chunk().await {
                        Ok(Some(bytes)) => {
                            if tx.send(Ok(bytes.to_vec())).is_err() {
                                // Reader was dropped; abort early.
                                break;
                            }
                        }
                        Ok(None) => break, // EOF
                        Err(e) => {
                            let _ = tx.send(Err(std::io::Error::other(e)));
                            break;
                        }
                    }
                }
                // `tx` is dropped here, which closes the channel and signals EOF
                // to the `SharePointStreamingReader`.
            });
        });

        Ok(Box::new(reader::SharePointStreamingReader::new(rx)) as Box<dyn std::io::Read + Send>)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if sharing::is_sharing_url(url_str.as_ref()) {
            let cache = self.sharing_url_cache.read().ok()?;
            cache.get(url_str.as_ref()).map(PathBuf::from)
        } else {
            None
        }
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

impl WritableFileSystem for SharePointFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        let name = parent_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let parent_dir = parent_path.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.create_dir_async(parent_dir, &name))?
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // Resolve drive ID: block_on_async is acceptable here because we are only
        // making a metadata API call, not streaming any file data.
        let (url, use_session) = block_on_async(async {
            let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
            let drive_id =
                sharing::resolve_drive_id_cached(self, &site_url, &drive_id_or_name).await?;

            if item_path.is_empty() {
                return Err(AppError::SharePointError(
                    "Cannot write file content to root".to_string(),
                ));
            }

            let url = format!(
                "{}/drives/{}/root:/{}:/content",
                self.base_url,
                drive_id,
                graph_api_utils::encode_item_path_for_api(&item_path)
            );

            // Use the resumable session path when the file is known to be large or
            // when size is unknown (safe default to avoid OOM on very large files).
            let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);
            Ok((url, use_session))
        })
        .and_then(|r| r)?;

        if !use_session {
            return Ok(Box::new(writer::SharePointWriter {
                mode: writer::SharePointUploadMode::SimplePut {
                    buffer: Vec::new(),
                    url,
                    auth_service: self.auth_service.clone(),
                    client: self.client.clone(),
                },
            }));
        }

        // Create the upload session upfront: another single metadata call.
        let upload_url = block_on_async(async {
            writer::create_upload_session(&self.client, &self.auth_service, &url)
                .await
                .map_err(AppError::Io)
        })
        .and_then(|r| r)?;

        // Channel for sending file chunks to the background upload task.
        // Capacity 2: provides backpressure so at most 2 chunks are buffered in flight.
        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        // Channel for the background task to return its final result to flush().
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        // Per-chunk ACK channel: background task sends () after each successful chunk
        // upload so write() can block at actual upload speed for accurate progress.
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        // Spawn the background upload task on the existing Tokio runtime.
        // If no runtime is available (e.g., in synchronous unit tests), create a
        // temporary multi-threaded runtime owned by the writer.
        let client = self.client.clone();
        let task_future = writer::background_upload_task(
            rx,
            result_tx,
            ack_tx,
            client,
            upload_url,
            size_hint,
            progress_callback,
            cancellation_token,
        );

        let owned_runtime = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(task_future);
                None
            }
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
                rt.spawn(task_future);
                Some(rt)
            }
        };

        Ok(Box::new(writer::SharePointWriter {
            mode: writer::SharePointUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(target);
            let drive_id =
                sharing::resolve_drive_id_cached(self, &site_url, &drive_id_or_name).await?;

            let url = format!(
                "{}/drives/{}/root:/{}",
                self.base_url,
                drive_id,
                graph_api_utils::encode_item_path_for_api(&item_path)
            );
            let body = serde_json::json!({
                "name": new_name
            });

            let response = self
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
                    "Failed to rename: {}",
                    err_body
                )));
            }

            Ok(())
        })?
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _owner: Option<isize>,
        _progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            for path in paths {
                let (site_url, drive_id_or_name, item_path) = sharing::parse_drive_path(path);
                let drive_id =
                    sharing::resolve_drive_id_cached(self, &site_url, &drive_id_or_name).await?;

                let url = format!(
                    "{}/drives/{}/root:/{}",
                    self.base_url,
                    drive_id,
                    graph_api_utils::encode_item_path_for_api(&item_path)
                );
                let response = self
                    .client
                    .delete(&url)
                    .bearer_auth(token.clone())
                    .send()
                    .await
                    .map_err(|e| AppError::SharePointError(e.to_string()))?;

                if !response.status().is_success() {
                    let err_body = response.text().await.unwrap_or_default();
                    log::error!("Failed to delete {}: {}", path.display(), err_body);
                }
            }
            Ok(())
        })?
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::application::file_service::make_conflict_callback;
        use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;

        let total = srcs.len();
        let show_all_buttons = total > 1;
        let conflict_cb = make_conflict_callback(owner);
        let mut overwrite_all = false;
        let mut skip_all = false;

        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                // 競合チェック: コピー先に同名ファイルが存在する場合はユーザーに確認する
                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let target_path = {
                    let s = dest.to_string_lossy();
                    if s.starts_with("https://") {
                        std::path::PathBuf::from(format!(
                            "{}/{}",
                            s.trim_end_matches('/'),
                            item_name
                        ))
                    } else {
                        dest.join(&item_name)
                    }
                };
                // block_on_async のネストを避けるため exists_async を直接 await する
                if self.exists_async(&target_path).await.unwrap_or(false) {
                    if skip_all {
                        continue;
                    }
                    if !overwrite_all {
                        match conflict_cb(&item_name, show_all_buttons) {
                            OverwriteChoice::Overwrite => {}
                            OverwriteChoice::OverwriteAll => overwrite_all = true,
                            OverwriteChoice::Skip => continue,
                            OverwriteChoice::SkipAll => {
                                skip_all = true;
                                continue;
                            }
                            OverwriteChoice::Cancel => return Err(AppError::OperationCancelled),
                        }
                    }
                }

                self.copy_item_async(
                    src,
                    dest,
                    None,
                    progress_callback,
                    cancellation_token,
                    total,
                    i,
                )
                .await?;
            }
            Ok(())
        })?
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<
            &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
        >,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        use crate::application::file_service::make_conflict_callback;
        use crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice;

        let total = srcs.len();
        let show_all_buttons = total > 1;
        let conflict_cb = make_conflict_callback(owner);
        let mut overwrite_all = false;
        let mut skip_all = false;

        block_on_async(async {
            for (i, src) in srcs.iter().enumerate() {
                if cancellation_token.is_some_and(|token| token.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                // 競合チェック: 移動先に同名ファイルが存在する場合はユーザーに確認する
                let target_path = {
                    let s = dest.to_string_lossy();
                    if s.starts_with("https://") {
                        std::path::PathBuf::from(format!(
                            "{}/{}",
                            s.trim_end_matches('/'),
                            item_name
                        ))
                    } else {
                        dest.join(&item_name)
                    }
                };
                // block_on_async のネストを避けるため exists_async を直接 await する
                if self.exists_async(&target_path).await.unwrap_or(false) {
                    if skip_all {
                        continue;
                    }
                    if !overwrite_all {
                        match conflict_cb(&item_name, show_all_buttons) {
                            OverwriteChoice::Overwrite => {}
                            OverwriteChoice::OverwriteAll => overwrite_all = true,
                            OverwriteChoice::Skip => continue,
                            OverwriteChoice::SkipAll => {
                                skip_all = true;
                                continue;
                            }
                            OverwriteChoice::Cancel => return Err(AppError::OperationCancelled),
                        }
                    }
                }

                // Fix B: 各ファイル移動前に 0% を通知してダイアログを早期生成させる
                if let Some(callback) = progress_callback {
                    callback(crate::domain::file_system::ProgressInfo {
                        total_items: total,
                        processed_items: i,
                        total_bytes: 1,
                        processed_bytes: 0,
                        current_item_name: item_name.clone(),
                    });
                }

                self.move_item_async(src, dest).await?;

                if let Some(callback) = progress_callback {
                    callback(crate::domain::file_system::ProgressInfo {
                        total_items: total,
                        processed_items: i + 1,
                        total_bytes: 1,
                        processed_bytes: 1,
                        current_item_name: item_name,
                    });
                }
            }
            Ok(())
        })?
    }

    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let dest_parent = src.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.copy_item_async(src, dest_parent, Some(new_name), None, None, 1, 0))?
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<SystemTime>,
        _modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }
}
