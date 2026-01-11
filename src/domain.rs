use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileType {
    Directory,
    File,
    Symlink,
    // Other types can be added as needed
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub file_type: FileType,
    pub size: u64,
    // Add more attributes like modified time later
}

pub trait FileSystem {
    fn list_directory(&self, path: &PathBuf) -> Result<Vec<FileItem>, Box<dyn std::error::Error>>;
}
