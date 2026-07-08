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
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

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

/// 「クラウドドライブ」セクション（`cloud://`）直下の項目を構築する（#656 / #664）。
///
/// 設定で有効なクラウドサービスのルートを [`cloud_services`] の定義順（#639、
/// 未設定は無効扱い）で列挙する。統合疑似 FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。
pub fn build_cloud_children(config_store: &Option<Arc<dyn ConfigStore>>) -> Vec<FileItem> {
    let config = config_store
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
        assert!(build_cloud_children(&None).is_empty());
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
        let store: Option<Arc<dyn ConfigStore>> = Some(Arc::new(FixedConfigStore(config)));
        let items = build_cloud_children(&store);
        assert_eq!(paths(&items), vec!["sharepoint-root://", "box://0"]);
    }

    #[test]
    fn test_all_disabled_is_empty() {
        let store: Option<Arc<dyn ConfigStore>> =
            Some(Arc::new(FixedConfigStore(AppConfig::default())));
        assert!(build_cloud_children(&store).is_empty());
    }
}
