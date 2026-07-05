//! 「クラウドドライブ」セクション（`cloud://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「クラウドドライブ」セクション見出しを ListView で開いたとき、設定で有効化
//! されたクラウドサービス（SharePoint / OneDrive / Google Drive / Dropbox / Box）の
//! ルートを項目として列挙する（#656）。実 FS を持たない合成ビューで、ツリーのセクション
//! 子構築（`build_tree_roots`）と同一の有効判定（#639、未設定は無効扱い）・同一の
//! ルートパスを使う。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::config::{AppConfig, ConfigStore};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `cloud://` 疑似パス本体。
pub const CLOUD_ROOT_PATH: &str = "cloud://";

/// クラウドサービス 1 件の定義（#656）。
///
/// ツリーのクラウドセクション子（`build_tree_roots`）・`cloud://` の合成リスティング・
/// 一覧アイコン適用が、ラベル/ルートパス/SVG/有効判定/ルート VirtualPath を
/// この単一ソースから引く（サービス追加・変更はここ 1 箇所で完結する）。
pub struct CloudServiceSpec {
    /// ローカライズ済み表示ラベル。
    pub label: fn() -> String,
    /// ルートロケーション文字列（`FileItem.path` に載せる形）。
    pub root_path: &'static str,
    /// ツリー/一覧アイコンの SVG リソース ID（resources.rc）。
    pub svg_res_id: u16,
    /// ルート VirtualPath（表示名付きセグメント等、`from_string` に頼らない正規形）。
    pub root_vpath: fn() -> VirtualPath,
    /// 設定上有効か（#639。未設定は無効）。
    pub enabled: fn(&AppConfig) -> bool,
}

/// 表示順（SharePoint→OneDrive→Google Drive→Dropbox→Box）そのままの定義列。
pub fn cloud_services() -> [CloudServiceSpec; 5] {
    [
        CloudServiceSpec {
            label: || crate::fl!("tree-sharepoint"),
            root_path: crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
            svg_res_id: 107,
            root_vpath: || {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::sharepoint_root_filesystem::SHAREPOINT_ROOT_PATH,
                ))
            },
            enabled: AppConfig::sharepoint_enabled,
        },
        CloudServiceSpec {
            label: || crate::fl!("tree-onedrive"),
            root_path: crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
            svg_res_id: 108,
            root_vpath: || {
                VirtualPath::Physical(PathBuf::from(
                    crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH,
                ))
            },
            enabled: AppConfig::onedrive_enabled,
        },
        CloudServiceSpec {
            label: || crate::fl!("tree-google-drive"),
            root_path: "gdrive://root",
            svg_res_id: 109,
            root_vpath: || VirtualPath::GoogleDrive {
                segments: vec![("root".into(), "Google Drive".into())],
            },
            enabled: AppConfig::google_drive_enabled,
        },
        CloudServiceSpec {
            label: || crate::fl!("tree-dropbox"),
            root_path: "https://www.dropbox.com/home",
            svg_res_id: 111,
            root_vpath: || VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home".to_string(),
            },
            enabled: AppConfig::dropbox_enabled,
        },
        CloudServiceSpec {
            label: || crate::fl!("tree-box"),
            root_path: "box://0",
            svg_res_id: 112,
            root_vpath: || VirtualPath::Box {
                segments: vec![("0".into(), "Box".into())],
            },
            enabled: AppConfig::box_enabled,
        },
    ]
}

/// `cloud://` 一覧の項目パス → サービス SVG リソース ID（該当なしは `None`）。
/// これらのルートパスは `cloud://` の合成リスティングにのみ項目として現れる。
pub fn service_svg_id(path: &str) -> Option<u16> {
    cloud_services()
        .iter()
        .find(|s| s.root_path == path)
        .map(|s| s.svg_res_id)
}

pub struct CloudRootFileSystem {
    config_store: Option<Arc<dyn ConfigStore>>,
}

impl CloudRootFileSystem {
    pub fn new(config_store: Option<Arc<dyn ConfigStore>>) -> Self {
        Self { config_store }
    }

    /// 有効なクラウドサービスのルート項目を [`cloud_services`] の定義順で構築する。
    fn build_children(&self) -> Vec<FileItem> {
        let config = self
            .config_store
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default();

        cloud_services()
            .iter()
            .filter(|svc| (svc.enabled)(&config))
            .map(|svc| {
                FileItem::new(
                    (svc.label)(),
                    PathBuf::from(svc.root_path),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    }
}

impl FileSystem for CloudRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 自ルート以外は列挙不可。再帰列挙する消費側（転送・外部ドラッグ）が誤って
        // 本 FS で子（sharepoint-root:// 等）を辿った場合、同じ一覧を返し続けると
        // 無限再帰でスタックオーバーフローするため、エラーで確実に止める。
        if path.to_string_lossy() != CLOUD_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == CLOUD_ROOT_PATH
    }

    /// サービスの固定配置（SharePoint→OneDrive→GD→Dropbox→Box）を表示にも保つ。
    /// ツリー側の `set_children_ordered` と同じ意図（#656）。
    fn preserves_listing_order(&self) -> bool {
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
        // 自ルート以外は本 FS の管轄外（list_directory と同じガード）。
        if path.to_string_lossy() != CLOUD_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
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
