use crate::domain::{FileItem, FileSystem, FileType};
use std::fs;
use std::path::Path;

pub struct LocalFileSystem;

impl LocalFileSystem {
    #[allow(dead_code)]
    pub fn new() -> Self {
        LocalFileSystem
    }
}

impl FileSystem for LocalFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        let mut items = Vec::new();
        if path.is_dir() {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let path = entry.path();
                let metadata = entry.metadata()?;
                let file_type_meta = entry.file_type()?;
                
                let file_type = if file_type_meta.is_dir() {
                    FileType::Directory
                } else if file_type_meta.is_file() {
                    FileType::File
                } else if file_type_meta.is_symlink() {
                    FileType::Symlink
                } else {
                    FileType::Unknown
                };

                let name = entry.file_name().to_string_lossy().to_string();
                let size = metadata.len();
                let last_modified = metadata.modified().ok();

                items.push(FileItem::new(name, path, file_type, size, last_modified));
            }
        }
        Ok(items)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut drives = Vec::new();
        unsafe {
            let bitmask = windows::Win32::Storage::FileSystem::GetLogicalDrives();
            if bitmask != 0 {
                for i in 0..26 {
                    if (bitmask >> i) & 1 == 1 {
                        let drive_letter = (b'A' + i) as char;
                         drives.push(format!("{}:\\", drive_letter));
                    }
                }
            }
        }
        Ok(drives)
    }
}
