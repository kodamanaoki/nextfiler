//! SharePoint トップノード（`sharepoint-root://`）／サイトノード（`sharepoint-site://`）の
//! 中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの SharePoint トップ／サイトノードを ListView で開いたとき、配下の登録サイト／
//! ライブラリを項目として列挙する（#609）。これらは単一の実 FS を持たず、登録フォルダー
//! （`RegisteredFolderManager`）を束ねる合成ビューであるため、ツリーの子構築
//! （`populate_sharepoint_root_children` / `populate_sharepoint_site_children`）と
//! 同一ソースから列挙する。
//!
//! - `sharepoint-root://` … 登録済みの通常サイト（`sharepoint-site://{site_url}` ノード）と
//!   デフォルトサイトのライブラリルートを列挙する。
//! - `sharepoint-site://{site_url}` … そのサイト配下のライブラリルートを列挙する。
//!
//! 実体の SharePoint コンテンツ（ライブラリ内）への遷移は、列挙したライブラリルート URL を
//! `SharePointFileSystem` が処理する。本 FS は登録フォルダーの読み出しのみで、ネットワーク
//! アクセスや認証は行わない。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `sharepoint-root://` 疑似パス本体。
pub const SHAREPOINT_ROOT_PATH: &str = "sharepoint-root://";
/// `sharepoint-site://` サイトノードのパス接頭辞。
pub const SHAREPOINT_SITE_PREFIX: &str = "sharepoint-site://";

/// サイト URL から表示名（末尾セグメント）を取り出す。`tree_controller::site_display_name` と同一。
fn site_display_name(site_url: &str) -> &str {
    site_url.rsplit('/').next().unwrap_or(site_url)
}

pub struct SharePointRootFileSystem {
    registered_folder_manager: Option<Arc<RegisteredFolderManager>>,
}

impl SharePointRootFileSystem {
    pub fn new(registered_folder_manager: Option<Arc<RegisteredFolderManager>>) -> Self {
        Self {
            registered_folder_manager,
        }
    }

    /// 登録済み SharePoint フォルダーを収集する（`VirtualPath::SharePoint` のみ）。
    fn sharepoint_folders(&self) -> Vec<crate::domain::config::RegisteredFolder> {
        let Some(mgr) = &self.registered_folder_manager else {
            return Vec::new();
        };
        mgr.get()
            .into_iter()
            .filter(|f| {
                matches!(
                    VirtualPath::from_string(&f.path),
                    VirtualPath::SharePoint { .. }
                )
            })
            .collect()
    }

    /// `sharepoint-root://` 直下の子（通常サイトノード＋デフォルトサイトのライブラリ）を構築する。
    ///
    /// ロジックは `TreeController::populate_sharepoint_root_children` と同一に保つ。
    fn build_root_children(&self) -> Vec<FileItem> {
        let mut items: Vec<(String, VirtualPath)> = Vec::new();

        for folder in self.sharepoint_folders() {
            let Some((site_url, library, _)) =
                VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            if site_url.contains('/') {
                // 通常サイト: 1サイト1ノード（sharepoint-site://）
                let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                    "{}{}",
                    SHAREPOINT_SITE_PREFIX, site_url
                )));
                if items.iter().any(|(_, p)| p == &site_vpath) {
                    continue;
                }
                let display_name = folder
                    .label
                    .clone()
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                items.push((display_name, site_vpath));
            } else {
                // デフォルトサイト: ライブラリルート URL で重複排除して SP 直下に配置
                let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, &[]);
                let library_root_vpath = VirtualPath::from_string(&library_root_url);
                if items.iter().any(|(_, p)| p == &library_root_vpath) {
                    continue;
                }
                let label = folder.label.clone().unwrap_or_else(|| library.clone());
                items.push((label, library_root_vpath));
            }
        }

        Self::into_file_items(items)
    }

    /// `sharepoint-site://{site_url}` 直下の子（そのサイトのライブラリルート）を構築する。
    ///
    /// ロジックは `TreeController::populate_sharepoint_site_children` と同一に保つ。
    fn build_site_children(&self, site_url: &str) -> Vec<FileItem> {
        let mut items: Vec<(String, VirtualPath)> = Vec::new();

        for folder in self.sharepoint_folders() {
            let Some((su, library, _)) = VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            if su != site_url {
                continue;
            }
            let library_root_url = VirtualPath::build_sharepoint_url(site_url, &library, &[]);
            let library_root_vpath = VirtualPath::from_string(&library_root_url);
            if items.iter().any(|(_, p)| p == &library_root_vpath) {
                continue;
            }
            let label = folder.label.clone().unwrap_or_else(|| library.clone());
            items.push((label, library_root_vpath));
        }

        Self::into_file_items(items)
    }

    fn into_file_items(items: Vec<(String, VirtualPath)>) -> Vec<FileItem> {
        items
            .into_iter()
            .map(|(label, vpath)| {
                FileItem::new(label, vpath.to_path_buf(), FileType::Directory, 0, None, 0)
            })
            .collect()
    }

    /// パス文字列から列挙対象の子を選ぶ。`sharepoint-site://` 接頭辞ならサイト配下、
    /// それ以外（`sharepoint-root://`）はルート直下を列挙する。
    fn children_for(&self, path: &Path) -> Vec<FileItem> {
        let s = path.to_string_lossy();
        if let Some(site_url) = s.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            self.build_site_children(site_url)
        } else {
            self.build_root_children()
        }
    }

    /// 本 FS が管轄する疑似ノードパスか。`sharepoint-root://`（トップ）と
    /// `sharepoint-site://{url}`（サイトノード）のみが正当で、列挙した子（実ライブラリの
    /// SharePoint URL 等）は管轄外。再帰列挙する消費側が子を辿って無限再帰しないよう
    /// list_directory / exists / get_item のガードに使う（#660）。
    fn is_managed_path(path: &Path) -> bool {
        let s = path.to_string_lossy();
        s == SHAREPOINT_ROOT_PATH || s.starts_with(SHAREPOINT_SITE_PREFIX)
    }
}

impl FileSystem for SharePointRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 疑似ノード（root / site）以外は列挙不可。列挙した子（実ライブラリ URL）を消費側が
        // 辿った場合、children_for のルートフォールバックが同じ一覧を返し続けて無限再帰する
        // ため、エラーで確実に止める（drives:// 等と同じ #660）。
        if !Self::is_managed_path(path) {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.children_for(path));
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        Self::is_managed_path(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示（`address_bar_path`）と揃える。
    /// `sharepoint-root://` は "SharePoint"、`sharepoint-site://{url}` はサイト名を返す。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        let s = path.to_string_lossy();
        if let Some(site_url) = s.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            Some(site_display_name(site_url).to_string())
        } else {
            Some("SharePoint".to_string())
        }
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // 疑似ノード以外は本 FS の管轄外（list_directory と同じガード #660）。
        if !Self::is_managed_path(path) {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        let name = self
            .get_display_name(path)
            .unwrap_or_else(|| "SharePoint".to_string());
        Ok(FileItem::new(
            name,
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

    fn fs_with(folders: &[(&str, Option<&str>)]) -> SharePointRootFileSystem {
        let mgr = Arc::new(RegisteredFolderManager::new());
        for (path, label) in folders {
            mgr.add_with_label(path.to_string(), label.map(|s| s.to_string()));
        }
        SharePointRootFileSystem::new(Some(mgr))
    }

    fn names(items: &[FileItem]) -> Vec<String> {
        items.iter().map(|i| i.name.clone()).collect()
    }

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_no_manager_is_empty() {
        let fs = SharePointRootFileSystem::new(None);
        assert!(fs.build_root_children().is_empty());
    }

    #[test]
    fn test_root_lists_normal_site_node() {
        // 通常サイト（/sites/ あり）は 1 サイト 1 ノード（sharepoint-site://）として列挙する。
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            None,
        )]);
        let items = fs.build_root_children();
        assert_eq!(names(&items), vec!["Team"]);
        assert_eq!(
            paths(&items),
            vec!["sharepoint-site://contoso.sharepoint.com/sites/Team"]
        );
    }

    #[test]
    fn test_root_dedups_multiple_libraries_of_same_site() {
        // 同一サイトに複数ライブラリを登録してもサイトノードは 1 つに重複排除する。
        let fs = fs_with(&[
            (
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
                None,
            ),
            (
                "https://contoso.sharepoint.com/sites/Team/Other%20Library",
                None,
            ),
        ]);
        let items = fs.build_root_children();
        assert_eq!(items.len(), 1);
        assert_eq!(
            paths(&items),
            vec!["sharepoint-site://contoso.sharepoint.com/sites/Team"]
        );
    }

    #[test]
    fn test_root_lists_default_site_library_directly() {
        // デフォルトサイト（/sites/ なし）はライブラリルートを SP 直下に配置する。
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/Shared%20Documents",
            Some("My Docs"),
        )]);
        let items = fs.build_root_children();
        assert_eq!(names(&items), vec!["My Docs"]);
        // 実体は SharePoint vpath（疑似ノードではない）。
        assert!(matches!(
            VirtualPath::from_string(&items[0].path.to_string_lossy()),
            VirtualPath::SharePoint { .. }
        ));
    }

    #[test]
    fn test_site_children_lists_libraries() {
        let fs = fs_with(&[
            (
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
                None,
            ),
            ("https://contoso.sharepoint.com/sites/Other/Docs", None),
        ]);
        let items = fs.build_site_children("contoso.sharepoint.com/sites/Team");
        assert_eq!(names(&items), vec!["Shared Documents"]);
        assert!(matches!(
            VirtualPath::from_string(&items[0].path.to_string_lossy()),
            VirtualPath::SharePoint { .. }
        ));
    }

    #[test]
    fn test_non_managed_path_is_error() {
        // 列挙した子（実ライブラリの SharePoint URL）は管轄外として弾き、再帰を止める。
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            None,
        )]);
        let library_url = Path::new("https://contoso.sharepoint.com/sites/Team/Shared Documents");
        assert!(!fs.exists(library_url));
        assert!(fs.get_item(library_url).is_err());
        // 疑似ノード（root / site）は従来どおり Directory として通す。
        assert!(fs.exists(Path::new(SHAREPOINT_ROOT_PATH)));
        assert!(fs.exists(Path::new(
            "sharepoint-site://contoso.sharepoint.com/sites/Team"
        )));
        assert!(fs.get_item(Path::new(SHAREPOINT_ROOT_PATH)).is_ok());
    }

    #[test]
    fn test_children_for_dispatches_by_path() {
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            None,
        )]);
        // root パスはサイトノードを返す。
        let root = fs.children_for(Path::new(SHAREPOINT_ROOT_PATH));
        assert_eq!(
            paths(&root),
            vec!["sharepoint-site://contoso.sharepoint.com/sites/Team"]
        );
        // site パスはライブラリを返す。
        let site = fs.children_for(Path::new(
            "sharepoint-site://contoso.sharepoint.com/sites/Team",
        ));
        assert_eq!(names(&site), vec!["Shared Documents"]);
    }
}
