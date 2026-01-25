use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub mod config;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    Directory,
    File,
    #[allow(dead_code)]
    Symlink,
    #[allow(dead_code)]
    Unknown,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        matches!(self, FileType::Directory)
    }
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub file_type: FileType,
    pub size: u64,
    #[allow(dead_code)]
    pub last_modified: Option<SystemTime>,
    pub attributes: u32,
}

impl FileItem {
    pub fn new(
        name: String,
        path: PathBuf,
        file_type: FileType,
        size: u64,
        last_modified: Option<SystemTime>,
        attributes: u32,
    ) -> Self {
        Self {
            name,
            path,
            file_type,
            size,
            last_modified,
            attributes,
        }
    }

    #[allow(dead_code)]
    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Directory
    }
}

/// Abstract interactions with the file system
pub trait FileSystem: Send + Sync {
    /// List items in the directory
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>>;

    /// Check if path exists
    fn exists(&self, path: &Path) -> bool;

    /// Get parent directory
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        path.parent().map(|p| p.to_path_buf())
    }

    /// List available drives
    fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>>;

    /// Set file attributes
    #[allow(dead_code)]
    fn set_attributes(
        &self,
        path: &Path,
        attributes: u32,
    ) -> Result<(), Box<dyn std::error::Error>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_item_creation() {
        let item = FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("/tmp/test.txt"),
            FileType::File,
            123,
            None,
            0,
        );
        assert_eq!(item.name, "test.txt");
        assert_eq!(item.file_type, FileType::File);
        assert!(!item.is_dir());
    }

    #[test]
    fn test_file_type_is_dir() {
        assert!(FileType::Directory.is_dir());
        assert!(!FileType::File.is_dir());
        assert!(!FileType::Symlink.is_dir());
        assert!(!FileType::Unknown.is_dir());
    }

    struct MockFileSystem;
    impl FileSystem for MockFileSystem {
        fn list_directory(
            &self,
            _path: &Path,
        ) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
            Ok(vec![])
        }
        fn set_attributes(
            &self,
            _path: &Path,
            _attributes: u32,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    #[test]
    fn test_filesystem_parent() {
        let fs = MockFileSystem;
        let path = PathBuf::from("C:\\foo\\bar");
        let parent = fs.parent(&path);
        assert_eq!(parent, Some(PathBuf::from("C:\\foo")));

        let root = PathBuf::from("C:\\");
        let parent_root = fs.parent(&root);
        assert_eq!(parent_root, None);
    }
}
