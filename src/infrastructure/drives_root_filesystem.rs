//! 「ドライブ」セクション（`drives://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「ドライブ」セクション見出しを ListView で開いたとき、ローカルドライブの
//! 一覧を項目として列挙する（#656）。旧「PC」シェルノードの置き換えで、実 FS を持たず
//! ローカル FS の `list_drives()` を束ねる合成ビュー。ツリーのセクション子構築
//! （`build_tree_roots`）と同一ソースから列挙する。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `drives://` 疑似パス本体。
pub const DRIVES_ROOT_PATH: &str = "drives://";

pub struct DrivesRootFileSystem {
    local_fs: Arc<dyn FileSystem>,
}

impl DrivesRootFileSystem {
    pub fn new(local_fs: Arc<dyn FileSystem>) -> Self {
        Self { local_fs }
    }

    /// ローカルドライブの一覧項目を構築する。
    fn build_children(&self) -> Vec<FileItem> {
        let drives = self.local_fs.list_drives().unwrap_or_default();
        drives
            .into_iter()
            .map(|d| {
                FileItem::new(
                    d.clone(),
                    PathBuf::from(d),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    }
}

impl FileSystem for DrivesRootFileSystem {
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
        Some(crate::fl!("tree-section-drives"))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        Ok(FileItem::new(
            crate::fl!("tree-section-drives"),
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
    use crate::tests::mocks::MockFileSystem;

    #[test]
    fn test_lists_local_drives() {
        // MockFileSystem::list_drives は固定で ["C:\\"] を返す。
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let fs = DrivesRootFileSystem::new(local);
        let items = fs.build_children();
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        assert_eq!(names, vec!["C:\\"]);
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
        assert_eq!(items[0].path, PathBuf::from("C:\\"));
    }
}
