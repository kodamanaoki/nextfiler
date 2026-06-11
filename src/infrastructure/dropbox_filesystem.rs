use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ListingSink, ProgressInfo, WritableFileSystem,
};
use crate::infrastructure::async_utils::block_on_async;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

pub mod api;
pub mod models;
pub(crate) mod reader;
pub(crate) mod writer;

pub const API_BASE_URL: &str = "https://api.dropboxapi.com/2";
pub const CONTENT_BASE_URL: &str = "https://content.dropboxapi.com/2";

/// `Dropbox-API-Arg` ヘッダー用に JSON を ASCII セーフな文字列へ変換する。
///
/// reqwest の `HeaderValue` は非 ASCII バイトを許可しないため、`arg.to_string()`
/// をそのまま渡すと日本語などを含む Dropbox パスでヘッダー生成に失敗する。
/// Dropbox Content API は HTTP ヘッダーに JSON を載せる際、非 ASCII 文字を
/// `\uXXXX`（BMP 外はサロゲートペア）でエスケープした形式を受理するため、
/// それに変換する。
pub(super) fn header_safe_json(value: &serde_json::Value) -> String {
    let json = value.to_string();
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", unit));
            }
        }
    }
    out
}

pub struct DropboxFileSystem {
    pub(super) auth_service: Arc<AuthService>,
    pub(super) client: reqwest::Client,
    pub(super) api_base_url: String,
    pub(super) content_base_url: String,
}

impl DropboxFileSystem {
    pub fn new(auth_service: Arc<AuthService>) -> Self {
        Self {
            auth_service,
            client: crate::infrastructure::http_client::new_client(),
            api_base_url: API_BASE_URL.to_string(),
            content_base_url: CONTENT_BASE_URL.to_string(),
        }
    }

    pub(super) fn get_token(&self) -> Result<String, AppError> {
        self.auth_service.get_access_token()
    }
}

// ─── FileSystem トレイト実装 ───────────────────────────────────────────────

impl FileSystem for DropboxFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let items = block_on_async(self.list_children_async(path))??;
        sink.push_batch(items);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        block_on_async(self.get_metadata_async(path))
            .ok()
            .and_then(|r| r.ok())
            .is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        block_on_async(self.get_metadata_async(path))?
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        reader::open_read(self, path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

// ─── WritableFileSystem トレイト実装 ──────────────────────────────────────

impl WritableFileSystem for DropboxFileSystem {
    fn create_dir(&self, parent_path: &Path, _owner: Option<isize>) -> Result<PathBuf, AppError> {
        block_on_async(self.create_dir_async(parent_path))?.map(|()| parent_path.to_path_buf())
    }

    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError> {
        block_on_async(self.create_file_async(parent_path, base_name))?
    }

    fn rename(&self, target: &Path, new_name: &str, _owner: Option<isize>) -> Result<(), AppError> {
        block_on_async(self.rename_async(target, new_name))?
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        // Dropbox は paths から file_name() で実名を導けるため names は使わない（#467）
        _names: Option<&[String]>,
        _owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.delete_items_async(paths, progress_callback, cancellation_token))?
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.copy_items_async(srcs, dest, progress_callback, cancellation_token))?
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        block_on_async(self.move_items_async(srcs, dest, progress_callback, cancellation_token))?
    }

    fn duplicate_item(
        &self,
        src: &Path,
        // 階層パスのため複製先は `src.parent()` から導出する（`dest_dir` は不要）。
        _dest_dir: &Path,
        new_name: &str,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        let parent = src.parent().unwrap_or(src);
        block_on_async(self.copy_item_async(src, parent, Some(new_name)))?
    }

    fn update_timestamps(
        &self,
        path: &Path,
        _created: Option<SystemTime>,
        modified: Option<SystemTime>,
        _accessed: Option<SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        if let Some(mtime) = modified {
            block_on_async(self.update_modified_time_async(path, mtime))??;
        }
        Ok(())
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Ok(())
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        writer::open_write(self, path, size_hint, progress_callback, cancellation_token)
    }
}

#[cfg(test)]
mod tests {
    use super::header_safe_json;

    #[test]
    fn header_safe_json_keeps_ascii_unchanged() {
        let v = serde_json::json!({ "path": "/Work/Reports/Q1.txt", "mode": "add" });
        let s = header_safe_json(&v);
        assert!(s.is_ascii());
        // ASCII のみなので serde_json の出力と一致する
        assert_eq!(s, v.to_string());
    }

    #[test]
    fn header_safe_json_escapes_non_ascii() {
        let v = serde_json::json!({ "path": "/日本語.txt" });
        let s = header_safe_json(&v);
        // すべて ASCII に変換され、reqwest の HeaderValue に載せられる
        assert!(s.is_ascii(), "output must be ASCII-only, got: {}", s);
        // 「日」= U+65E5 が 日 にエスケープされる
        assert!(s.contains("\\u65e5"), "got: {}", s);
        assert!(!s.contains('日'));
        // 構造とパスの ASCII 部分は保持される
        assert!(s.contains("\"path\""));
        assert!(s.contains(".txt"));
    }

    #[test]
    fn header_safe_json_escapes_non_bmp_as_surrogate_pair() {
        // 絵文字 😀 = U+1F600 はサロゲートペア 😀 になる
        let v = serde_json::json!({ "path": "/😀.txt" });
        let s = header_safe_json(&v);
        assert!(s.is_ascii());
        assert!(s.contains("\\ud83d\\ude00"), "got: {}", s);
    }
}
