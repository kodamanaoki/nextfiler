use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    Directory,
    File,
    Symlink,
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
}

impl FileItem {
    pub fn new(name: String, path: PathBuf, file_type: FileType, size: u64, last_modified: Option<SystemTime>) -> Self {
        Self {
            name,
            path,
            file_type,
            size,
            last_modified,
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
        );
        assert_eq!(item.name, "test.txt");
        assert_eq!(item.file_type, FileType::File);
        assert!(!item.is_dir());
    }
}
