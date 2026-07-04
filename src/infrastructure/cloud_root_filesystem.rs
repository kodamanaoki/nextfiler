//! 「クラウドドライブ」セクション（`cloud://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「クラウドドライブ」セクション見出しを ListView で開いたとき、設定で有効化
//! されたクラウドサービス（SharePoint / OneDrive / Google Drive / Dropbox / Box）の
//! ルートを項目として列挙する（#656）。実 FS を持たない合成ビューで、ツリーのセクション
//! 子構築（`build_tree_roots`）と同一の有効判定（#639、未設定は無効扱い）・同一の
//! ルートパスを使う。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::config::ConfigStore;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `cloud://` 疑似パス本体。
pub const CLOUD_ROOT_PATH: &str = "cloud://";

pub struct CloudRootFileSystem {
    config_store: Option<Arc<dyn ConfigStore>>,
}

impl CloudRootFileSystem {
    pub fn new(config_store: Option<Arc<dyn ConfigStore>>) -> Self {
        Self { config_store }
    }

    /// 有効なクラウドサービスのルート項目を構築する。
    ///
    /// ラベル・ルートパスはツリーのクラウドセクション子（`build_tree_roots`）と同一に保つ。
    fn build_children(&self) -> Vec<FileItem> {
        let config = self
            .config_store
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();

        let mut services: Vec<(String, &str)> = Vec::new();
        if config.sharepoint_enabled() {
            services.push((
                crate::fl!("tree-sharepoint"),
                crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
            ));
        }
        if config.onedrive_enabled() {
            services.push((
                crate::fl!("tree-onedrive"),
                crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
            ));
        }
        if config.google_drive_enabled() {
            services.push((crate::fl!("tree-google-drive"), "gdrive://root"));
        }
        if config.dropbox_enabled() {
            services.push((crate::fl!("tree-dropbox"), "https://www.dropbox.com/home"));
        }
        if config.box_enabled() {
            services.push((crate::fl!("tree-box"), "box://0"));
        }

        services
            .into_iter()
            .map(|(label, path)| {
                FileItem::new(label, PathBuf::from(path), FileType::Directory, 0, None, 0)
            })
            .collect()
    }
}

impl FileSystem for CloudRootFileSystem {
    fn list_directory(
        &self,
        _path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, _path: &Path) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示と揃えてローカライズ名を返す。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some(crate::fl!("tree-section-cloud"))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        Ok(FileItem::new(
            crate::fl!("tree-section-cloud"),
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AppConfig, BoxConfig, SharePointConfig};

    struct FixedConfigStore(AppConfig);

    impl ConfigStore for FixedConfigStore {
        fn load(&self) -> AppConfig {
            self.0.clone()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_no_store_lists_nothing() {
        // ConfigStore 未投入＝既定設定（全サービス無効、#639）は空。
        let fs = CloudRootFileSystem::new(None);
        assert!(fs.build_children().is_empty());
    }

    #[test]
    fn test_lists_only_enabled_services() {
        let config = AppConfig {
            sharepoint: Some(SharePointConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            box_storage: Some(BoxConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let fs = CloudRootFileSystem::new(Some(Arc::new(FixedConfigStore(config))));
        let items = fs.build_children();
        assert_eq!(paths(&items), vec!["sharepoint-root://", "box://0"]);
    }

    #[test]
    fn test_all_disabled_is_empty() {
        let fs = CloudRootFileSystem::new(Some(Arc::new(FixedConfigStore(AppConfig::default()))));
        assert!(fs.build_children().is_empty());
    }
}
