use crate::domain::file_system::{FileItem, FileSystem, FileType};
use crate::infrastructure::filetime_utils::filetime_to_system_time;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, GetLogicalDrives,
    WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use super::archive;
use super::crud;
use super::transfer;

pub struct LocalFileSystem;

impl Default for LocalFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalFileSystem {
    pub fn new() -> Self {
        LocalFileSystem
    }
}

impl FileSystem for LocalFileSystem {
    fn list_directory(&self, path: &Path) -> Result<Vec<FileItem>, Box<dyn std::error::Error>> {
        let mut items = Vec::new();

        if let Some(parent) = path.parent() {
            items.push(FileItem::new(
                "..".to_string(),
                parent.to_path_buf(),
                FileType::ParentDir,
                0,
                None,
                FILE_ATTRIBUTE_DIRECTORY.0,
            ));
        }

        let path_str = path.to_string_lossy().to_string();
        let pattern = if path_str.ends_with('\\') {
            format!("{}*", path_str)
        } else {
            format!("{}\\*", path_str)
        };

        let pattern_wide: Vec<u16> = pattern.encode_utf16().chain(std::iter::once(0)).collect();
        let mut find_data = WIN32_FIND_DATAW::default();

        unsafe {
            let handle = match FindFirstFileW(PCWSTR(pattern_wide.as_ptr()), &mut find_data) {
                Ok(h) => h,
                Err(e) => {
                    let err_code = e.code().0 as u32;
                    // 2: ERROR_FILE_NOT_FOUND, 3: ERROR_PATH_NOT_FOUND
                    if err_code == 2 || err_code == 3 {
                        if !path.exists() {
                            return Err(format!("Path not found: {}", path.display()).into());
                        }
                        return Ok(items);
                    }
                    // その他のエラー（アクセス拒否など）はエラーとして返す
                    return Err(Box::new(e));
                }
            };

            if handle == INVALID_HANDLE_VALUE {
                let e = windows::core::Error::from_win32();
                let err_code = e.code().0 as u32;
                if err_code == 2 || err_code == 3 {
                    if !path.exists() {
                        return Err(format!("Path not found: {}", path.display()).into());
                    }
                    return Ok(items);
                }
                return Err(Box::new(e));
            }

            loop {
                let len = find_data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(find_data.cFileName.len());
                let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

                if name != "." && name != ".." {
                    let is_directory =
                        (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    let is_reparse_point = (find_data.dwFileAttributes
                        & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                        != 0;

                    let file_type = if is_directory {
                        FileType::Directory
                    } else if name.to_lowercase().ends_with(".zip") {
                        FileType::Archive
                    } else if is_reparse_point {
                        FileType::Symlink
                    } else {
                        FileType::File
                    };

                    let size =
                        ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
                    let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);
                    let full_path = path.join(&name);

                    items.push(FileItem::new(
                        name,
                        full_path,
                        file_type,
                        size,
                        last_modified,
                        find_data.dwFileAttributes,
                    ));
                }

                if FindNextFileW(handle, &mut find_data).is_err() {
                    break;
                }
            }
            let _ = FindClose(handle);
        }

        Ok(items)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn list_drives(&self) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let mut drives = Vec::new();
        unsafe {
            let bitmask = GetLogicalDrives();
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

    fn set_attributes(
        &self,
        path: &Path,
        attributes: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        crud::set_attributes(path, attributes)
    }

    fn create_dir(
        &self,
        parent_path: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        crud::create_dir(parent_path, owner)
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        crud::create_file(parent_path, base_name)
    }

    fn rename(
        &self,
        target: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        log::info!(
            "LocalFileSystem::rename: target={:?}, new_name={}",
            target,
            new_name
        );
        match crud::rename(target, new_name, owner) {
            Ok(_) => {
                log::info!("LocalFileSystem::rename: Success");
                Ok(())
            }
            Err(e) => {
                log::error!("LocalFileSystem::rename: Failed - {}", e);
                Err(e)
            }
        }
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        log::info!("LocalFileSystem::delete_items: paths={:?}", paths);
        match crud::delete_items(paths, owner) {
            Ok(_) => {
                log::info!("LocalFileSystem::delete_items: Success");
                Ok(())
            }
            Err(e) => {
                log::error!("LocalFileSystem::delete_items: Failed - {}", e);
                Err(e)
            }
        }
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        log::info!(
            "LocalFileSystem::copy_items: srcs={:?}, dest={:?}",
            srcs,
            dest
        );
        match transfer::copy_items(srcs, dest, owner) {
            Ok(_) => {
                log::info!("LocalFileSystem::copy_items: Success");
                Ok(())
            }
            Err(e) => {
                log::error!("LocalFileSystem::copy_items: Failed - {}", e);
                Err(e)
            }
        }
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        log::info!(
            "LocalFileSystem::move_items: srcs={:?}, dest={:?}",
            srcs,
            dest
        );
        match transfer::move_items(srcs, dest, owner) {
            Ok(_) => {
                log::info!("LocalFileSystem::move_items: Success");
                Ok(())
            }
            Err(e) => {
                log::error!("LocalFileSystem::move_items: Failed - {}", e);
                Err(e)
            }
        }
    }

    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        transfer::duplicate_item(src, new_name, owner)
    }

    fn update_last_modified(
        &self,
        path: &Path,
        time: SystemTime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        crud::update_last_modified(path, time)
    }

    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        archive::compress_items(srcs, dest, owner)
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        archive::extract_items(src, dest, owner)
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, Box<dyn std::error::Error>> {
        let path_str = path.to_string_lossy().to_string();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut find_data = WIN32_FIND_DATAW::default();

        unsafe {
            let handle = FindFirstFileW(PCWSTR(path_wide.as_ptr()), &mut find_data)?;
            if handle == INVALID_HANDLE_VALUE {
                return Err(format!("Path not found: {}", path.display()).into());
            }
            let _ = FindClose(handle);

            let len = find_data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(find_data.cFileName.len());
            let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

            let is_directory = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let is_reparse_point = (find_data.dwFileAttributes
                & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                != 0;

            let file_type = if is_directory {
                FileType::Directory
            } else if name.to_lowercase().ends_with(".zip") {
                FileType::Archive
            } else if is_reparse_point {
                FileType::Symlink
            } else {
                FileType::File
            };

            let size = ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);
            let last_modified = filetime_to_system_time(find_data.ftLastWriteTime);

            Ok(FileItem::new(
                name,
                path.to_path_buf(),
                file_type,
                size,
                last_modified,
                find_data.dwFileAttributes,
            ))
        }
    }
}
