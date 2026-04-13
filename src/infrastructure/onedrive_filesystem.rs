use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ProgressInfo, WritableFileSystem};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::upload_config::SIMPLE_UPLOAD_LIMIT;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

pub mod api;
pub(crate) mod download;
pub(crate) mod reader;
pub(crate) mod upload;
pub mod writer;

#[cfg(test)]
#[path = "onedrive_filesystem/tests.rs"]
mod tests;

pub use api::OneDriveType;

pub struct OneDriveFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    pub drive_type: OneDriveType,
    base_url: String,
    /// 共有リンク URL → 正規 webUrl のキャッシュ（BackSpace ナビゲーション用）
    sharing_url_cache: std::sync::RwLock<std::collections::HashMap<String, String>>,
}

impl OneDriveFileSystem {
    pub fn new(auth_service: Arc<AuthService>, drive_type: OneDriveType) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_type,
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
            sharing_url_cache: std::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    /// テスト用にベース URL を差し替える
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_string();
        self
    }

    fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }

    /// OneDrive URL を `(url_prefix, item_path)` に分解する。
    fn parse_onedrive_path(path: &Path) -> (String, String) {
        let url_str = path.to_string_lossy();
        if let Ok(parsed) = url::Url::parse(url_str.as_ref()) {
            let host = parsed.host_str().unwrap_or("").to_string();
            let segments: Vec<String> = parsed
                .path_segments()
                .map(|segs| {
                    segs.map(|s| {
                        urlencoding::decode(s)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| s.to_string())
                    })
                    .filter(|s| !s.is_empty())
                    .collect()
                })
                .unwrap_or_default();

            if host.contains("-my.sharepoint.com")
                && segments.first().map(|s| s.as_str()) == Some("personal")
            {
                // Business OneDrive: /personal/{username}/{library}/{item...}
                // segments[2] はドキュメントライブラリ名（"Documents"）でドライブルートに相当する。
                // Graph API では /me/drive/root がこのライブラリルートに対応するため、
                // url_prefix にライブラリ名まで含め、item_path はライブラリ以降のパスのみとする。
                let url_prefix = if segments.len() >= 3 {
                    format!("https://{}/personal/{}/{}", host, segments[1], segments[2])
                } else if segments.len() >= 2 {
                    format!("https://{}/personal/{}", host, segments[1])
                } else {
                    format!("https://{}", host)
                };
                let item_path = if segments.len() > 3 {
                    segments[3..].join("/")
                } else {
                    String::new()
                };
                (url_prefix, item_path)
            } else if host.contains("-my.sharepoint.com") {
                // ポータル URL (例: https://tenant-my.sharepoint.com/my) の場合、
                // /my はブラウザのポータルパスであり実際のフォルダではないためルートとして扱う。
                let portal_segments = ["my", "_layouts", "_api"];
                let item_path = if segments
                    .first()
                    .map(|s| portal_segments.contains(&s.as_str()))
                    .unwrap_or(false)
                {
                    segments[1..].join("/")
                } else {
                    segments.join("/")
                };
                (format!("https://{}", host), item_path)
            } else {
                // Consumer OneDrive (onedrive.live.com)
                // ブラウザの ?id= から展開されたパスは /personal/{user_id}/{items...} の形式になる。
                // personal/{user_id} はドライブコンテナを表すため item_path から除外する。
                let item_path = if segments.first().map(|s| s.as_str()) == Some("personal")
                    && segments.len() >= 2
                {
                    segments[2..].join("/")
                } else {
                    segments.join("/")
                };
                (format!("https://{}", host), item_path)
            }
        } else {
            (String::new(), String::new())
        }
    }

    /// `url_prefix` と `item_path`（デコード済み）から OneDrive VirtualPath URL を組み立てる。
    /// パスセグメントをパーセントエンコードして RFC 3986 準拠の URL を返す。
    fn build_onedrive_url(url_prefix: &str, item_path: &str) -> String {
        if item_path.is_empty() {
            url_prefix.to_string()
        } else {
            let encoded = item_path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(|s| urlencoding::encode(s).into_owned())
                .collect::<Vec<_>>()
                .join("/");
            format!("{}/{}", url_prefix.trim_end_matches('/'), encoded)
        }
    }

    /// Graph API URL の `/me/drive/root:/{path}` 形式で使う item_path をパーセントエンコードする。
    /// `parse_onedrive_path` がデコードした item_path を API URL に埋め込む前に使用する。
    fn encode_item_path_for_api(item_path: &str) -> String {
        item_path
            .split('/')
            .map(|s| urlencoding::encode(s).into_owned())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// 共有リンクかどうかを判定する。
    fn is_sharing_url(url_str: &str) -> bool {
        // 個人用 OneDrive 短縮共有リンク（例: https://1drv.ms/f/c/...）
        if url_str.contains("1drv.ms") {
            return true;
        }
        // OneDrive for Business 共有リンク: /:X:/g/ のセグメントを含む (例: /:f:/g/, /:fl:/g/)
        url_str.contains("/:") && url_str.contains(":/g/")
    }
}

// ─── #53: FileSystem トレイト骨格 / #54-57: 各メソッド実装 ────────────────

impl FileSystem for OneDriveFileSystem {
    /// #54: ディレクトリ一覧取得（ページネーション対応）
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_directory_async(path))?
    }

    /// #56: アイテム存在確認（404 = 存在しない）
    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.exists_async(path))
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// 共有リンクを正規 URL に解決する。
    /// `list_sharing_url_async` で取得した webUrl をキャッシュから返す。
    fn resolve_canonical_path(&self, path: &Path) -> Option<PathBuf> {
        let url_str = path.to_string_lossy();
        if !Self::is_sharing_url(url_str.as_ref()) {
            return None;
        }
        self.sharing_url_cache
            .read()
            .ok()
            .and_then(|cache| cache.get(url_str.as_ref()).map(PathBuf::from))
    }

    /// #55: アイテムメタデータ取得
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))?
    }

    /// #57: ストリーミングダウンロード（バックグラウンドスレッド方式）
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        download::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

// ─── #58-64: WritableFileSystem 実装 ─────────────────────────────────────

impl WritableFileSystem for OneDriveFileSystem {
    // ─── #59 ──────────────────────────────────────────────────────────────
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<(), AppError> {
        let name = parent_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let parent_dir = parent_path.parent().unwrap_or_else(|| Path::new(""));
        block_on_async(self.create_dir_async(parent_dir, &name))?
    }

    // ─── #60 ──────────────────────────────────────────────────────────────
    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    // ─── #58 ──────────────────────────────────────────────────────────────
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);

        if item_path.is_empty() {
            return Err(AppError::OneDriveError(
                "Cannot write file content to drive root".to_string(),
            ));
        }

        let content_url = format!(
            "{}/me/drive/root:/{}:/content",
            self.base_url,
            Self::encode_item_path_for_api(&item_path)
        );

        // 4 MB 以下はシンプル PUT、それ以外（またはサイズ不明）はアップロードセッション
        let use_session = size_hint.is_none_or(|s| s as usize > SIMPLE_UPLOAD_LIMIT);

        if !use_session {
            // トークンは同期的に取得し、バックグラウンドタスクへ渡す。
            // これにより Write トレイト実装内での block_on_async が不要になる。
            let access_token = self
                .auth_service
                .get_access_token()
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;

            let (bytes_tx, bytes_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
            let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();

            let task_future = upload::background_simple_put_task(
                bytes_rx,
                result_tx,
                self.client.clone(),
                access_token,
                content_url,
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

            return Ok(Box::new(writer::OneDriveWriter {
                mode: writer::OneDriveUploadMode::SimplePut {
                    buffer: Vec::new(),
                    tx: Some(bytes_tx),
                    result_rx: Some(result_rx),
                    _runtime: owned_runtime,
                },
            }));
        }

        let upload_url = block_on_async(async {
            upload::create_upload_session(&self.client, &self.auth_service, &content_url)
                .await
                .map_err(AppError::Io)
        })
        .and_then(|r| r)?;

        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        let (result_tx, result_rx) = std::sync::mpsc::channel::<std::io::Result<()>>();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();

        let client = self.client.clone();
        let task_future = upload::background_upload_task(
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

        Ok(Box::new(writer::OneDriveWriter {
            mode: writer::OneDriveUploadMode::UploadSession {
                chunk_buf: Vec::new(),
                tx: Some(tx),
                ack_rx,
                result_rx,
                _runtime: owned_runtime,
            },
        }))
    }

    // ─── #61 ──────────────────────────────────────────────────────────────
    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    // ─── #62 ──────────────────────────────────────────────────────────────
    fn delete_items(
        &self,
        paths: &[PathBuf],
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(async {
            let token = self.get_token()?;

            for path in paths {
                let (_, item_path) = Self::parse_onedrive_path(path);
                let url = if item_path.is_empty() {
                    format!("{}/me/drive/root", self.base_url)
                } else {
                    format!(
                        "{}/me/drive/root:/{}",
                        self.base_url,
                        Self::encode_item_path_for_api(&item_path)
                    )
                };

                let response = self
                    .client
                    .delete(&url)
                    .bearer_auth(token.clone())
                    .send()
                    .await
                    .map_err(|e| AppError::OneDriveError(e.to_string()))?;

                if !response.status().is_success() {
                    let err_body = response.text().await.unwrap_or_default();
                    log::error!("Failed to delete {}: {}", path.display(), err_body);
                }
            }
            Ok(())
        })?
    }

    // ─── #63 ──────────────────────────────────────────────────────────────
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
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
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                let target_path = {
                    let s = dest.to_string_lossy();
                    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), item_name))
                };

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

    // ─── #64 ──────────────────────────────────────────────────────────────
    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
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
                if cancellation_token.is_some_and(|t| t.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }

                let item_name = src
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();

                let target_path = {
                    let s = dest.to_string_lossy();
                    PathBuf::from(format!("{}/{}", s.trim_end_matches('/'), item_name))
                };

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

                if let Some(callback) = progress_callback {
                    callback(ProgressInfo {
                        total_items: total,
                        processed_items: i,
                        total_bytes: 1,
                        processed_bytes: 0,
                        current_item_name: item_name.clone(),
                    });
                }

                self.move_item_async(src, dest).await?;

                if let Some(callback) = progress_callback {
                    callback(ProgressInfo {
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
