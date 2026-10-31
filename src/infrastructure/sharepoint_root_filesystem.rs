//! A read-only pseudo file system that supplies the contents of the SharePoint top node
//! (`sharepoint-root://`) and the site node (`sharepoint-site://`).
//!
//! When the SharePoint top / site node of the tree is opened in the ListView, the registered
//! sites / libraries under it are enumerated as items (#609). These have no single actual FS of
//! their own; they are a synthetic view that bundles the bookmarks (`RegisteredFolderManager`),
//! so they are enumerated from the same source as the child construction of the tree
//! (`populate_sharepoint_root_children` / `populate_sharepoint_site_children`).
//!
//! - `sharepoint-root://` … enumerates the registered ordinary sites
//!   (`sharepoint-site://{site_url}` nodes) and the library roots of the default site.
//! - `sharepoint-site://{site_url}` … enumerates the library roots under that site.
//!
//! Navigation into the actual SharePoint content (inside a library) is handled by
//! `SharePointFileSystem` with the enumerated library root URL. This FS only reads the
//! bookmarks and performs no network access or authentication.
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The `sharepoint-root://` pseudo path itself.
pub const SHAREPOINT_ROOT_PATH: &str = "sharepoint-root://";
/// The path prefix of the `sharepoint-site://` site node.
pub const SHAREPOINT_SITE_PREFIX: &str = "sharepoint-site://";

/// Extracts the display name (the last segment) from a site URL. Identical to
/// `tree_controller::site_display_name`.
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

    /// Collects the registered SharePoint folders (only `VirtualPath::SharePoint`).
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

    /// Builds the children directly under `sharepoint-root://` (the ordinary site nodes + the
    /// libraries of the default site).
    ///
    /// The logic is kept identical to `TreeController::populate_sharepoint_root_children`.
    fn build_root_children(&self) -> Vec<FileItem> {
        let mut items: Vec<(String, VirtualPath)> = Vec::new();

        for folder in self.sharepoint_folders() {
            let Some((site_url, library, _)) =
                VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            if site_url.contains('/') {
                // Ordinary site: one node per site (sharepoint-site://)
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
                // Default site: deduplicate by the library root URL and place directly under SP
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

    /// Builds the children directly under `sharepoint-site://{site_url}` (the library roots of
    /// that site).
    ///
    /// The logic is kept identical to `TreeController::populate_sharepoint_site_children`.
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

    /// Chooses the children to enumerate from the path string. With the `sharepoint-site://`
    /// prefix it enumerates under the site; otherwise (`sharepoint-root://`) directly under the
    /// root.
    fn children_for(&self, path: &Path) -> Vec<FileItem> {
        let s = path.to_string_lossy();
        if let Some(site_url) = s.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            self.build_site_children(site_url)
        } else {
            self.build_root_children()
        }
    }

    /// Whether it is a pseudo node path under the jurisdiction of this FS. Only
    /// `sharepoint-root://` (the top) and `sharepoint-site://{url}` (a site node) are valid; the
    /// enumerated children (the SharePoint URL of an actual library, etc.) are outside its
    /// jurisdiction. It is used as the guard of list_directory / exists / get_item so that a
    /// consumer that enumerates recursively does not follow the children into infinite
    /// recursion (#660).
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
        // Anything other than a pseudo node (root / site) cannot be enumerated. If a consumer
        // follows an enumerated child (the URL of an actual library), the root fallback of
        // children_for would keep returning the same listing and recurse infinitely, so it is
        // reliably stopped with an error (the same #660 as drives:// and the like).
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

    /// The name used for tab names and various displays. It is in line with the address bar
    /// display (`address_bar_path`). `sharepoint-root://` gives "SharePoint" and
    /// `sharepoint-site://{url}` gives the site name.
    fn get_display_name(&self, path: &Path) -> Option<String> {
        let s = path.to_string_lossy();
        if let Some(site_url) = s.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            Some(site_display_name(site_url).to_string())
        } else {
            Some("SharePoint".to_string())
        }
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // Anything other than a pseudo node is outside the jurisdiction of this FS (the same guard
        // as list_directory, #660).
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
        // An ordinary site (with /sites/) is enumerated as one node per site
        // (sharepoint-site://).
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
        // Even if multiple libraries of the same site are registered, the site node is
        // deduplicated into one.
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
        // The default site (without /sites/) places the library root directly under SP.
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/Shared%20Documents",
            Some("My Docs"),
        )]);
        let items = fs.build_root_children();
        assert_eq!(names(&items), vec!["My Docs"]);
        // The actual item is a SharePoint vpath (not a pseudo node).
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
        // An enumerated child (the SharePoint URL of an actual library) is rejected as outside
        // the jurisdiction, which stops the recursion.
        let fs = fs_with(&[(
            "https://contoso.sharepoint.com/sites/Team/Shared%20Documents",
            None,
        )]);
        let library_url = Path::new("https://contoso.sharepoint.com/sites/Team/Shared Documents");
        assert!(!fs.exists(library_url));
        assert!(fs.get_item(library_url).is_err());
        // Pseudo nodes (root / site) are let through as a Directory as before.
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
        // The root path returns the site nodes.
        let root = fs.children_for(Path::new(SHAREPOINT_ROOT_PATH));
        assert_eq!(
            paths(&root),
            vec!["sharepoint-site://contoso.sharepoint.com/sites/Team"]
        );
        // A site path returns the libraries.
        let site = fs.children_for(Path::new(
            "sharepoint-site://contoso.sharepoint.com/sites/Team",
        ));
        assert_eq!(names(&site), vec!["Shared Documents"]);
    }
}
