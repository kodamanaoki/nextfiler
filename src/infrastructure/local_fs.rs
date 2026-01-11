use crate::domain::{FileItem, FileSystem, FileType};
use std::path::PathBuf;

pub struct LocalFileSystem;

impl LocalFileSystem {
    pub fn new() -> Self {
        LocalFileSystem
    }
}

impl FileSystem for LocalFileSystem {
    fn list_directory(&self, path: &PathBuf) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        // Todo: Implement using win32 or std::fs
        Ok(vec![])
    }
}
