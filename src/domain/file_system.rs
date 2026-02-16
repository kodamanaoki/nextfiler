use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    File,
    Directory,
    Symlink,
    Archive,
    ParentDir,
    Unknown,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        matches!(self, FileType::Directory | FileType::ParentDir)
    }
}

#[derive(Debug, Clone)]
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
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
    fn set_attributes(
        &self,
        path: &Path,
        attributes: u32,
    ) -> Result<(), Box<dyn std::error::Error>>;

    // ========== Write Operations ==========

    /// Create a new directory
    fn create_dir(
        &self,
        parent_path: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// Create a new file
    /// Returns the path of the created file
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>>;

    /// Rename an item
    fn rename(
        &self,
        target: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// batch delete
    fn delete_items(
        &self,
        paths: &[PathBuf],
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// batch copy
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// batch move
    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// duplicate item
    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// Update the last modified time of a file or directory
    fn update_last_modified(
        &self,
        path: &Path,
        time: SystemTime,
    ) -> Result<(), Box<dyn std::error::Error>>;

    // ========== Compression / Decompression ==========

    /// Compress items into a single archive
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// Extract an archive to a destination
    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), Box<dyn std::error::Error>>;

    /// Get a single file item by path
    fn get_item(&self, path: &Path) -> Result<FileItem, Box<dyn std::error::Error>>;
}
