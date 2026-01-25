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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_list_directory() {
        // Create a temporary directory
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();

        // Create a file
        let file_path = temp_path.join("test_file.txt");
        let mut file = File::create(&file_path).expect("Failed to create test file");
        writeln!(file, "Hello").expect("Failed to write to test file");

        // Create a subdirectory
        let dir_path = temp_path.join("test_subdir");
        std::fs::create_dir(&dir_path).expect("Failed to create test subdir");

        // Initialize LocalFileSystem
        let fs = LocalFileSystem::new();

        // List directory
        let items = fs
            .list_directory(temp_path)
            .expect("Failed to list directory");

        // Verify content
        let mut found_file = false;
        let mut found_dir = false;

        for item in items {
            if item.name == "test_file.txt" {
                assert_eq!(item.file_type, FileType::File);
                found_file = true;
            } else if item.name == "test_subdir" {
                assert_eq!(item.file_type, FileType::Directory);
                found_dir = true;
            }
        }

        assert!(found_file, "test_file.txt not found");
        assert!(found_dir, "test_subdir not found");
    }

    #[test]
    fn test_exists() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let file_path = temp_path.join("exists_test.txt");
        {
            File::create(&file_path).expect("Failed to create file");
        }

        let fs = LocalFileSystem::new();
        assert!(fs.exists(&file_path), "File should exist");
        assert!(fs.exists(temp_path), "Directory should exist");
        assert!(
            !fs.exists(&temp_path.join("non_existent")),
            "Non-existent path should not exist"
        );
    }

    #[test]
    fn test_list_drives() {
        // ドライブ一覧が取得できることを確認
        let fs = LocalFileSystem::new();
        let drives = fs.list_drives().expect("ドライブ一覧の取得に失敗");
        assert!(!drives.is_empty(), "ドライブが1つ以上存在するべき");
        // Windows では通常 C: ドライブが存在する
        assert!(
            drives.iter().any(|d| d.starts_with("C:")),
            "C:ドライブが見つかるべき"
        );
    }

    #[test]
    fn test_list_directory_nonexistent() {
        // 存在しないディレクトリの一覧取得がエラーになることを確認
        let fs = LocalFileSystem::new();
        let result = fs.list_directory(std::path::Path::new("C:\\nonexistent_path_12345_xyz"));
        assert!(result.is_err(), "存在しないパスはエラーになるべき");
    }

    #[test]
    fn test_list_directory_empty() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let fs = LocalFileSystem::new();
        let items = fs
            .list_directory(temp_dir.path())
            .expect("Failed to list empty directory");
        assert!(items.is_empty(), "空のディレクトリは空のリストを返すこと");
    }

    #[test]
    fn test_set_attributes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let file_path = temp_dir.path().join("attr_test.txt");
        {
            File::create(&file_path).expect("Failed to create file");
        }

        let fs = LocalFileSystem::new();
        
        // 読み取り専用属性 (FILE_ATTRIBUTE_READONLY = 1) を設定
        fs.set_attributes(&file_path, 1)
            .expect("属性の設定に失敗");

        // 属性が反映されたか確認
        use windows::Win32::Storage::FileSystem::GetFileAttributesW;
        use windows::core::PCWSTR;

        let path_str = file_path.to_string_lossy().to_string();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
        
        let attr = unsafe {
            GetFileAttributesW(PCWSTR(path_wide.as_ptr()))
        };
        
        assert_ne!(attr, u32::MAX, "属性の取得に失敗");
        assert_eq!(attr & 1, 1, "読み取り専用属性が設定されていること");

        // 属性を元に戻す (FILE_ATTRIBUTE_NORMAL = 128)
        fs.set_attributes(&file_path, 128)
            .expect("属性のリセットに失敗");
            
        let attr_normal = unsafe {
            GetFileAttributesW(PCWSTR(path_wide.as_ptr()))
        };
        assert_eq!(attr_normal & 1, 0, "読み取り専用属性が解除されていること");
    }
}
