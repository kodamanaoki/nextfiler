use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

fn block_on_async<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R> + Send,
    R: Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => std::thread::scope(|s| s.spawn(move || rt.block_on(future)).join().unwrap()),
        Err(_) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(future)
        }
    }
}

/// OneDrive の種別（個人用 / Business 用）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OneDriveType {
    /// 個人用 OneDrive (onedrive.live.com)
    Personal,
    /// OneDrive for Business (-my.sharepoint.com/personal/...)
    Business,
}

#[derive(Deserialize, Debug)]
struct GraphResponse<T> {
    value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Deserialize, Debug)]
struct GraphItem {
    #[allow(dead_code)]
    id: String,
    name: String,
    size: u64,
    folder: Option<serde_json::Value>,
    #[serde(rename = "lastModifiedDateTime")]
    last_modified: String,
}

/// 同期的な Read を提供する OneDrive ストリーミングリーダー。
/// バックグラウンドスレッドがチャンクをチャンネルに送り込み、
/// `read()` がチャンネルからブロッキング受信することで
/// 実ネットワーク速度で進捗を反映できる。
struct OneDriveStreamingReader {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    pending: Option<Vec<u8>>,
    pending_offset: usize,
}

impl OneDriveStreamingReader {
    fn new(rx: std::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>) -> Self {
        Self {
            rx,
            pending: None,
            pending_offset: 0,
        }
    }
}

impl std::io::Read for OneDriveStreamingReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(chunk) = &self.pending {
                let remaining = chunk.len() - self.pending_offset;
                if remaining > 0 {
                    let to_copy = remaining.min(buf.len());
                    buf[..to_copy].copy_from_slice(
                        &chunk[self.pending_offset..self.pending_offset + to_copy],
                    );
                    self.pending_offset += to_copy;
                    if self.pending_offset >= chunk.len() {
                        self.pending = None;
                        self.pending_offset = 0;
                    }
                    return Ok(to_copy);
                }
            }

            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    self.pending = Some(bytes);
                    self.pending_offset = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0), // チャンネルクローズ = EOF
            }
        }
    }
}

pub struct OneDriveFileSystem {
    auth_service: Arc<AuthService>,
    client: reqwest::Client,
    pub drive_type: OneDriveType,
    base_url: String,
}

impl OneDriveFileSystem {
    pub fn new(auth_service: Arc<AuthService>, drive_type: OneDriveType) -> Self {
        Self {
            auth_service,
            client: reqwest::Client::new(),
            drive_type,
            base_url: "https://graph.microsoft.com/v1.0".to_string(),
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
    ///
    /// - `url_prefix`: 子 URL を再構築するためのベース
    ///   - Consumer: `"https://onedrive.live.com"`
    ///   - Business: `"https://{tenant}-my.sharepoint.com/personal/{username}"`
    /// - `item_path`: Graph API `/me/drive/root:/{item_path}` に渡すドライブ内パス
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
                // Business: /personal/{username}/{item_path...}
                let url_prefix = if segments.len() >= 2 {
                    format!("https://{}/personal/{}", host, segments[1])
                } else {
                    format!("https://{}", host)
                };
                let item_path = if segments.len() > 2 {
                    segments[2..].join("/")
                } else {
                    String::new()
                };
                (url_prefix, item_path)
            } else {
                // Consumer: ホストは onedrive.live.com
                let item_path = segments.join("/");
                (format!("https://{}", host), item_path)
            }
        } else {
            (String::new(), String::new())
        }
    }

    /// `url_prefix` と `item_path` から OneDrive URL を組み立てる。
    fn build_onedrive_url(url_prefix: &str, item_path: &str) -> String {
        if item_path.is_empty() {
            url_prefix.to_string()
        } else {
            format!("{}/{}", url_prefix.trim_end_matches('/'), item_path)
        }
    }

    // ─── #54: list_directory ──────────────────────────────────────────────

    async fn list_directory_async(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let (url_prefix, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let initial_url = if item_path.is_empty() {
            format!("{}/me/drive/root/children", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}:/children",
                self.base_url, item_path
            )
        };

        let mut items = Vec::new();

        // ルート以外では ".." 親ディレクトリエントリを先頭に追加
        if !item_path.is_empty() {
            let parent_item_path = match item_path.rfind('/') {
                Some(pos) => item_path[..pos].to_string(),
                None => String::new(),
            };
            let parent_url = Self::build_onedrive_url(&url_prefix, &parent_item_path);
            items.push(FileItem::new(
                "..".to_string(),
                PathBuf::from(parent_url),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        // ページネーション対応 (@odata.nextLink)
        let mut next_url: Option<String> = Some(initial_url);
        while let Some(url) = next_url.take() {
            let response = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            if !response.status().is_success() {
                let err_body = response.text().await.unwrap_or_default();
                return Err(AppError::OneDriveError(format!(
                    "Graph API error: {}",
                    err_body
                )));
            }

            let json: GraphResponse<GraphItem> = response
                .json()
                .await
                .map_err(|e| AppError::OneDriveError(e.to_string()))?;

            for gi in json.value {
                let file_type = if gi.folder.is_some() {
                    FileType::Directory
                } else {
                    FileType::File
                };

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
                    PathBuf::from(Self::build_onedrive_url(&url_prefix, &new_item_path)),
                    file_type,
                    gi.size,
                    last_modified,
                    0,
                ));
            }

            next_url = json.next_link;
        }

        Ok(items)
    }

    // ─── #55: get_item ────────────────────────────────────────────────────

    async fn get_item_async(&self, path: &Path) -> Result<FileItem, AppError> {
        let (url_prefix, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!("{}/me/drive/root:/{}", self.base_url, item_path)
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::PathNotFound(path.display().to_string()));
        }

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        let gi: GraphItem = response
            .json()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        let file_type = if gi.folder.is_some() {
            FileType::Directory
        } else {
            FileType::File
        };

        let last_modified = chrono::DateTime::parse_from_rfc3339(&gi.last_modified)
            .ok()
            .map(SystemTime::from);

        Ok(FileItem::new(
            gi.name,
            PathBuf::from(Self::build_onedrive_url(&url_prefix, &item_path)),
            file_type,
            gi.size,
            last_modified,
            0,
        ))
    }

    // ─── #56: exists ──────────────────────────────────────────────────────

    async fn exists_async(&self, path: &Path) -> Result<bool, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        let url = if item_path.is_empty() {
            format!("{}/me/drive/root", self.base_url)
        } else {
            format!("{}/me/drive/root:/{}", self.base_url, item_path)
        };

        let response = self
            .client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::OneDriveError(e.to_string()))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }

        if !response.status().is_success() {
            let err_body = response.text().await.unwrap_or_default();
            return Err(AppError::OneDriveError(format!(
                "Graph API error: {}",
                err_body
            )));
        }

        Ok(true)
    }
}

// ─── #53: FileSystem トレイト骨格 / #54-57: 各メソッド実装 ────────────────

impl FileSystem for OneDriveFileSystem {
    /// #54: ディレクトリ一覧取得（ページネーション対応）
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, AppError> {
        block_on_async(self.list_directory_async(path))
    }

    /// #56: アイテム存在確認（404 = 存在しない）
    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.exists_async(path)).unwrap_or(false)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// #55: アイテムメタデータ取得
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_item_async(path))
    }

    /// #57: ストリーミングダウンロード（バックグラウンドスレッド方式）
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let (_, item_path) = Self::parse_onedrive_path(path);
        let token = self.get_token()?;

        // パスベースのコンテンツ URL を使用
        let url = if item_path.is_empty() {
            format!("{}/me/drive/root/content", self.base_url)
        } else {
            format!(
                "{}/me/drive/root:/{}:/content",
                self.base_url, item_path
            )
        };

        // 有界チャンネル: 最大 4 チャンク先読みでメモリ使用量を抑制
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
        let client = self.client.clone();

        std::thread::spawn(move || {
            // 各スレッドが独自のシングルスレッド Tokio ランタイムを持つ
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to build Tokio runtime for OneDrive download");

            rt.block_on(async move {
                let mut response = match client.get(&url).bearer_auth(&token).send().await {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        let err = r.text().await.unwrap_or_default();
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

                // レスポンスボディをチャンク単位でストリーミング
                loop {
                    match response.chunk().await {
                        Ok(Some(bytes)) => {
                            if tx.send(Ok(bytes.to_vec())).is_err() {
                                // リーダーがドロップ済み → 早期終了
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
                // tx がドロップされるとチャンネルが閉じ、リーダーに EOF が通知される
            });
        });

        Ok(Box::new(OneDriveStreamingReader::new(rx)) as Box<dyn std::io::Read + Send>)
    }

    fn fs_type_id(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_consumer_onedrive_root() {
        let path = PathBuf::from("https://onedrive.live.com");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_consumer_onedrive_subfolder() {
        let path = PathBuf::from("https://onedrive.live.com/Documents/folder");
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(prefix, "https://onedrive.live.com");
        assert_eq!(item_path, "Documents/folder");
    }

    #[test]
    fn test_parse_business_onedrive_root() {
        let path = PathBuf::from(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com",
        );
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com"
        );
        assert_eq!(item_path, "");
    }

    #[test]
    fn test_parse_business_onedrive_subfolder() {
        let path = PathBuf::from(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/folder",
        );
        let (prefix, item_path) = OneDriveFileSystem::parse_onedrive_path(&path);
        assert_eq!(
            prefix,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com"
        );
        assert_eq!(item_path, "Documents/folder");
    }

    #[test]
    fn test_build_onedrive_url_empty_path() {
        let url = OneDriveFileSystem::build_onedrive_url("https://onedrive.live.com", "");
        assert_eq!(url, "https://onedrive.live.com");
    }

    #[test]
    fn test_build_onedrive_url_with_path() {
        let url = OneDriveFileSystem::build_onedrive_url(
            "https://onedrive.live.com",
            "Documents/folder",
        );
        assert_eq!(url, "https://onedrive.live.com/Documents/folder");
    }

    #[test]
    fn test_build_onedrive_url_business() {
        let url = OneDriveFileSystem::build_onedrive_url(
            "https://contoso-my.sharepoint.com/personal/user_contoso_com",
            "Documents/report.xlsx",
        );
        assert_eq!(
            url,
            "https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/report.xlsx"
        );
    }
}
