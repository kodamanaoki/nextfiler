//! A read-only pseudo file system that supplies the contents of the OneDrive top node
//! (`onedrive-root://`).
//!
//! When the OneDrive top node of the tree is opened in the ListView, the roots of the Personal /
//! Business drives under it are enumerated as items (#608). `onedrive-root://` has no single
//! actual FS of its own; it is a synthetic view that bundles two OneDrive accounts (Personal /
//! Business), so it enumerates from the same source as the child construction of the tree
//! (`populate_onedrive_root_children`).
//!
//! - Signed-in drive … the root of the actual URL is enumerated (labeled with the actual user
//!   name).
//! - Drive not signed in … shown as a placeholder item (`onedrive-personal://` /
//!   `onedrive-business://`), and on a double click the presentation layer shows a sign-in
//!   confirmation dialog.
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::application::auth_service::AuthService;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The `onedrive-root://` pseudo path itself.
pub const ONEDRIVE_ROOT_PATH: &str = "onedrive-root://";
/// The placeholder path of Personal when not signed in. It must match the value that the
/// presentation layer checks for.
pub const ONEDRIVE_PERSONAL_PATH: &str = "onedrive-personal://";
/// The placeholder path of Business when not signed in. It must match the value that the
/// presentation layer checks for.
pub const ONEDRIVE_BUSINESS_PATH: &str = "onedrive-business://";

pub struct OneDriveRootFileSystem {
    personal_auth: Option<Arc<AuthService>>,
    business_auth: Option<Arc<AuthService>>,
}

impl OneDriveRootFileSystem {
    pub fn new(
        personal_auth: Option<Arc<AuthService>>,
        business_auth: Option<Arc<AuthService>>,
    ) -> Self {
        Self {
            personal_auth,
            business_auth,
        }
    }

    /// Builds the root items of the Personal / Business drives.
    ///
    /// The logic is kept identical to `TreeController::populate_onedrive_root_children`.
    fn build_children(&self) -> Vec<FileItem> {
        let mut items: Vec<FileItem> = Vec::new();

        // Personal: if authenticated, the actual user-name label + the actual URL; if not signed
        // in, the placeholder
        let (personal_label, personal_path) = if let Some(auth) = &self.personal_auth
            && auth.is_authenticated().unwrap_or(false)
        {
            let display = auth
                .get_user_display()
                .ok()
                .flatten()
                .unwrap_or_else(|| "OneDrive".to_string());
            (
                format!("{} - Personal", display),
                "https://onedrive.live.com".to_string(),
            )
        } else {
            (
                crate::fl!("tree-onedrive-personal"),
                ONEDRIVE_PERSONAL_PATH.to_string(),
            )
        };
        items.push(FileItem::new(
            personal_label,
            PathBuf::from(personal_path),
            FileType::Directory,
            0,
            None,
            0,
        ));

        // Business: if authenticated, the actual URL is fetched through the API; if not signed
        // in, the placeholder
        let (business_label, business_path) = if let Some(auth) = &self.business_auth
            && auth.is_authenticated().unwrap_or(false)
        {
            let od_fs = OneDriveFileSystem::new(auth.clone(), OneDriveType::Business);
            if let Ok(Ok(web_url)) = block_on_async(od_fs.get_drive_root_url()) {
                let display = auth
                    .get_user_display()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "OneDrive".to_string());
                let suffix = auth
                    .get_organization_display()
                    .unwrap_or_else(|_| "Business".to_string());
                (format!("{} - {}", display, suffix), web_url)
            } else {
                (
                    crate::fl!("tree-onedrive-business"),
                    ONEDRIVE_BUSINESS_PATH.to_string(),
                )
            }
        } else {
            (
                crate::fl!("tree-onedrive-business"),
                ONEDRIVE_BUSINESS_PATH.to_string(),
            )
        };
        items.push(FileItem::new(
            business_label,
            PathBuf::from(business_path),
            FileType::Directory,
            0,
            None,
            0,
        ));

        items
    }
}

impl FileSystem for OneDriveRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // Anything other than its own root cannot be enumerated. If a consumer that enumerates
        // recursively (transfer, external drag) mistakenly follows a child (an actual URL or a
        // placeholder) through this FS, continuing to return the same listing would overflow the
        // stack by infinite recursion, so it is reliably stopped with an error (the same #660 as
        // drives:// and the like).
        if path.to_string_lossy() != ONEDRIVE_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == ONEDRIVE_ROOT_PATH
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// The name used for tab names and various displays. In line with the address bar display
    /// (`address_bar_path`), the pseudo root is always shown as "OneDrive". The default
    /// implementation would return the `file_name()` of `onedrive-root://` ("onedrive-root:"),
    /// so it is overridden (#608).
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some("OneDrive".to_string())
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // Anything other than its own root is outside the jurisdiction of this FS (the same guard
        // as list_directory, #660).
        if path.to_string_lossy() != ONEDRIVE_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            "OneDrive".to_string(),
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
    use crate::domain::file_system::collect_directory;

    #[test]
    fn test_root_lists_personal_and_business_placeholders() {
        // If no authentication service has been supplied, placeholders are enumerated for both
        // Personal and Business.
        let fs = OneDriveRootFileSystem::new(None, None);
        let items = collect_directory(&fs, Path::new(ONEDRIVE_ROOT_PATH)).unwrap();
        let paths: Vec<String> = items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect();
        assert_eq!(paths, vec![ONEDRIVE_PERSONAL_PATH, ONEDRIVE_BUSINESS_PATH]);
    }

    #[test]
    fn test_non_root_path_is_error() {
        // Paths under it (an actual URL, a placeholder) are rejected by enumeration, existence and
        // get_item alike, which stops the recursion.
        let fs = OneDriveRootFileSystem::new(None, None);
        assert!(!fs.exists(Path::new(ONEDRIVE_PERSONAL_PATH)));
        assert!(fs.get_item(Path::new(ONEDRIVE_PERSONAL_PATH)).is_err());
        assert!(collect_directory(&fs, Path::new("https://onedrive.live.com")).is_err());
    }
}
