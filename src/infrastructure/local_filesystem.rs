use crate::domain::{FileItem, FileSystem, FileType};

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
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FindClose, FindFirstFileW, FindNextFileW, WIN32_FIND_DATAW,
        };
        use windows::core::PCWSTR;

        let mut items = Vec::new();
        let path_str = path.to_string_lossy().to_string();
        // Append \* to list contents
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
                Err(_) => {
                    // If failed, it might be empty or not accessible.
                    // We return empty list for now unless path itself is invalid.
                    if !path.exists() {
                        return Err(format!("Path not found: {}", path.display()).into());
                    }
                    return Ok(items);
                }
            };

            if handle == INVALID_HANDLE_VALUE {
                // Should be covered by Err case of FindFirstFileW in new windows crate versions usually,
                // but checking just in case if Ok(INVALID) is somehow returned.
                if !path.exists() {
                    return Err(format!("Path not found: {}", path.display()).into());
                }
                return Ok(items);
            }

            loop {
                let len = find_data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(find_data.cFileName.len());
                let name = String::from_utf16_lossy(&find_data.cFileName[0..len]);

                // Skip . and ..
                if name != "." && name != ".." {
                    let file_type =
                        if (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                            FileType::Directory
                        } else {
                            FileType::File
                        };

                    // Combine high and low part of file size
                    let size =
                        ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);

                    // Convert FILETIME to SystemTime logic skipped for brevity/safety as before
                    let last_modified = None;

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

    fn set_attributes(
        &self,
        path: &Path,
        attributes: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW};
        use windows::core::PCWSTR;

        let path_str = path.to_string_lossy().to_string();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            if SetFileAttributesW(
                PCWSTR(path_wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(attributes),
            )
            .is_ok()
            {
                Ok(())
            } else {
                Err("Failed to set file attributes".into())
            }
        }
    }
}
