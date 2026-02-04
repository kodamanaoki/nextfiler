use crate::domain::file_system::{FileItem, FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, FindClose, FindFirstFileW, FindNextFileW,
    GetLogicalDrives, SetFileAttributesW, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_RENAMEONCOLLISION, FileOperation, IFileOperation,
    IShellItem, SHCreateItemFromParsingName,
};
use windows::core::{PCWSTR, w};

fn system_time_to_filetime(time: SystemTime) -> FILETIME {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let intervals = duration.as_nanos() as u64 / 100 + 116444736000000000;
    FILETIME {
        dwLowDateTime: (intervals & 0xFFFFFFFF) as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    }
}

fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let unix_ticks = ticks.checked_sub(116444736000000000)?;
    Some(UNIX_EPOCH + std::time::Duration::from_nanos(unix_ticks * 100))
}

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
                    if !path.exists() {
                        return Err(format!("Path not found: {}", path.display()).into());
                    }
                    return Ok(items);
                }
            };

            if handle == INVALID_HANDLE_VALUE {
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
                    let is_directory =
                        (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    let is_reparse_point = (find_data.dwFileAttributes
                        & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0)
                        != 0;

                    let file_type = if is_directory {
                        FileType::Directory
                    } else {
                        // シンプルなアーカイブ判定（拡張子のみ）
                        // 将来的にはArchiveProviderを使用して判定する
                        if name.to_lowercase().ends_with(".zip") {
                            FileType::Archive
                        } else if is_reparse_point {
                            // シンボリックリンク等（ファイルとして扱うが型はSymlinkにする）
                            // 注: ディレクトリのシンボリックリンクは is_directory が true になることが多い
                            FileType::Symlink
                        } else {
                            FileType::File
                        }
                    };

                    // Combine high and low part of file size
                    let size =
                        ((find_data.nFileSizeHigh as u64) << 32) | (find_data.nFileSizeLow as u64);

                    // Convert FILETIME to SystemTime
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

    fn create_dir(
        &self,
        parent_path: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION)?;
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }

            let name_wide: Vec<u16> = parent_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let psi: IShellItem = SHCreateItemFromParsingName(
                PCWSTR(name_wide.as_ptr()),
                None::<&windows::Win32::System::Com::IBindCtx>,
            )?;

            let folder_name = w!("New Folder");
            file_op.NewItem(&psi, FILE_ATTRIBUTE_DIRECTORY.0, folder_name, None, None)?;
            file_op.PerformOperations()?;
        }
        Ok(())
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let target_path = parent_path.join(base_name);
        match std::fs::File::create(&target_path) {
            Ok(_) => Ok(target_path),
            Err(e) => Err(Box::new(e)),
        }
    }

    fn rename(
        &self,
        target: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)?;

            let path_str = target.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            let new_name_wide: Vec<u16> =
                new_name.encode_utf16().chain(std::iter::once(0)).collect();

            let shell_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None)?;

            file_op.RenameItem(&shell_item, PCWSTR(new_name_wide.as_ptr()), None)?;
            file_op.PerformOperations()?;
        }
        Ok(())
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            // FOF_ALLOWUNDO is important for Recycle Bin
            file_op.SetOperationFlags(FOF_ALLOWUNDO)?;
        }

        for path in paths {
            let path_str = path.to_string_lossy();
            let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(shell_item) = SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(path_wide.as_ptr()), None)
                {
                    let _ = file_op.DeleteItem(&shell_item, None);
                }
            }
        }
        unsafe {
            file_op.PerformOperations()?;
        }
        Ok(())
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            file_op.SetOperationFlags(FOF_RENAMEONCOLLISION)?;

            // Ensure destination directory exists
            if !dest.exists() {
                log::info!("copy_items: Creating destination directory: {:?}", dest);
                if let Err(e) = std::fs::create_dir_all(dest) {
                    log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
                    return Err(Box::new(e));
                }
            }

            let dst_str = dest.to_string_lossy();
            log::info!("copy_items: dest = {}", dst_str); // Debug log
            let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();

            let dst_item_res = SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None);
            if let Err(ref e) = dst_item_res {
                log::error!("SHCreateItemFromParsingName (dest) failed: {:?}", e);
            }
            let dst_item: IShellItem = dst_item_res?;

            for src in srcs {
                let src_str = src.to_string_lossy();
                let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(src_item) = SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(src_wide.as_ptr()), None)
                {
                    let _ = file_op.CopyItem(&src_item, &dst_item, None, None);
                }
            }
            // PerformOperations
            let op_result = file_op.PerformOperations();
            if let Err(e) = op_result {
                // Avoid using e.message() or ? which might trigger the panic
                return Err(format!("File operation failed with HRESULT: {:?}", e.code()).into());
            }
        }
        Ok(())
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            file_op.SetOperationFlags(FOF_ALLOWUNDO)?;

            // Ensure destination directory exists
            if !dest.exists() {
                log::info!("move_items: Creating destination directory: {:?}", dest);
                if let Err(e) = std::fs::create_dir_all(dest) {
                    log::error!("Failed to create destination directory {:?}: {:?}", dest, e);
                    return Err(Box::new(e));
                }
            }

            let dst_str = dest.to_string_lossy();
            let dst_wide: Vec<u16> = dst_str.encode_utf16().chain(std::iter::once(0)).collect();
            let dst_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(dst_wide.as_ptr()), None)?;

            for src in srcs {
                let src_str = src.to_string_lossy();
                let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(src_item) = SHCreateItemFromParsingName::<
                    PCWSTR,
                    Option<&windows::Win32::System::Com::IBindCtx>,
                    IShellItem,
                >(PCWSTR(src_wide.as_ptr()), None)
                {
                    let _ = file_op.MoveItem(&src_item, &dst_item, None, None);
                }
            }
            file_op.PerformOperations()?;
        }
        Ok(())
    }

    /// duplicate item
    fn duplicate_item(
        &self,
        src: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let owner_hwnd = owner
            .map(|h| HWND(h as *mut _))
            .unwrap_or(HWND(std::ptr::null_mut()));
        let file_op: IFileOperation =
            unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };

        unsafe {
            if !owner_hwnd.0.is_null() {
                let _ = file_op.SetOwnerWindow(owner_hwnd);
            }
            file_op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION)?;

            let src_str = src.to_string_lossy();
            let src_wide: Vec<u16> = src_str.encode_utf16().chain(std::iter::once(0)).collect();
            let src_item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(src_wide.as_ptr()), None)?;

            let new_name_wide: Vec<u16> =
                new_name.encode_utf16().chain(std::iter::once(0)).collect();

            if let Some(parent_path) = src.parent() {
                let parent_str = parent_path.to_string_lossy();
                let parent_wide: Vec<u16> = parent_str
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let parent_item: IShellItem =
                    SHCreateItemFromParsingName(PCWSTR(parent_wide.as_ptr()), None)?;

                let _ = file_op.CopyItem(
                    &src_item,
                    &parent_item,
                    PCWSTR(new_name_wide.as_ptr()),
                    None,
                );
                file_op.PerformOperations()?;
            } else {
                return Err("Source has no parent".into());
            }
        }
        Ok(())
    }

    fn update_last_modified(
        &self,
        path: &Path,
        time: SystemTime,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
        };

        // Convert SystemTime to FILETIME
        let ft = system_time_to_filetime(time);

        let path_str = path.to_string_lossy();
        let path_wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

        unsafe {
            // FILE_FLAG_BACKUP_SEMANTICS is required to open a directory handle
            let handle = CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                FILE_WRITE_ATTRIBUTES.0, // Access
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )?;

            if handle == INVALID_HANDLE_VALUE {
                return Err(format!("Failed to open file: {}", path_str).into());
            }

            // Set LastWriteTime
            let result = SetFileTime(handle, None, None, Some(&ft));
            let _ = windows::Win32::Foundation::CloseHandle(handle);

            if result.is_err() {
                return Err(format!("Failed to set file time: {}", path_str).into());
            }
        }

        Ok(())
    }

    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        _owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::fs::File;
        use std::io::{Read, Write};
        use zip::write::SimpleFileOptions;

        let file = File::create(dest)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o755);

        for src in srcs {
            if !src.exists() {
                continue;
            }

            // If selected item is a directory, walk it.
            if src.is_dir() {
                let walk_dir = walkdir::WalkDir::new(src);
                for entry in walk_dir {
                    let entry = entry?;
                    let path = entry.path();

                    // Logic to make relative path
                    // If we select "C:\Data\Folder", and inside is "C:\Data\Folder\Sub",
                    // We want zip to contain "Folder/Sub".
                    // So we strip "C:\Data" (parent of src) from the path.

                    let root_parent = src.parent().unwrap_or(src);
                    let name = path
                        .strip_prefix(root_parent)?
                        .to_string_lossy()
                        .replace('\\', "/");

                    if path.is_file() {
                        zip.start_file(&name, options)?;
                        let mut f = File::open(path)?;
                        let mut buffer = Vec::new();
                        f.read_to_end(&mut buffer)?;
                        zip.write_all(&buffer)?;
                    } else if !name.is_empty() {
                        zip.add_directory(&name, options)?;
                    }
                }
            } else {
                // Single file
                if let Some(name) = src.file_name() {
                    let name_str = name.to_string_lossy();
                    zip.start_file(name_str, options)?;
                    let mut f = File::open(src)?;
                    let mut buffer = Vec::new();
                    f.read_to_end(&mut buffer)?;
                    zip.write_all(&buffer)?;
                }
            }
        }
        zip.finish()?;
        Ok(())
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        _owner: Option<isize>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::fs::File::open(src)?;
        let mut archive = zip::ZipArchive::new(file)?;

        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;

            // Validate path to prevent Zip Slip
            // The zip crate sanitizes ".." somewhat but it is good to be careful
            // We want to extract to `dest`.
            // If file.name() is "folder/file.txt", we join `dest` + "folder/file.txt".

            let outpath = match file.enclosed_name() {
                Some(path) => dest.join(path),
                None => continue,
            };

            if file.name().ends_with('/') {
                std::fs::create_dir_all(&outpath)?;
            } else {
                if let Some(p) = outpath.parent() {
                    if !p.exists() {
                        std::fs::create_dir_all(p)?;
                    }
                }
                let mut outfile = std::fs::File::create(&outpath)?;
                std::io::copy(&mut file, &mut outfile)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    use tempfile::TempDir;

    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    struct ComGuard;

    impl ComGuard {
        fn new() -> Self {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            ComGuard
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }

    #[test]
    fn test_list_directory() {
        // list_directory uses FindFirstFileW which doesn't need COM, but good to have consistency if it changes.
        // Actually it doesn't need it right now.
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let file_path = temp_path.join("test_file.txt");
        File::create(&file_path).expect("Failed to create test file");
        let dir_path = temp_path.join("test_subdir");
        std::fs::create_dir(&dir_path).expect("Failed to create test subdir");

        let fs = LocalFileSystem::new();
        let items = fs
            .list_directory(temp_path)
            .expect("Failed to list directory");

        let mut found_file = false;
        let mut found_dir = false;

        for item in items {
            if item.name == "test_file.txt" {
                assert_eq!(item.file_type, FileType::File);
                assert!(item.last_modified.is_some());
                found_file = true;
            } else if item.name == "test_subdir" {
                assert_eq!(item.file_type, FileType::Directory);
                found_dir = true;
            }
        }
        assert!(found_file);
        assert!(found_dir);

        // Test listing subdirectory to verify ".." exists and points to parent
        let sub_items = fs
            .list_directory(&dir_path)
            .expect("Failed to list subdirectory");

        // Find ".."
        let parent_entry = sub_items.iter().find(|i| i.name == "..");
        assert!(
            parent_entry.is_some(),
            "'..' entry not found in subdirectory"
        );
        let parent_entry = parent_entry.unwrap();
        assert_eq!(parent_entry.file_type, FileType::ParentDir);
        assert_eq!(parent_entry.path, temp_path.to_path_buf());
    }

    #[test]
    fn test_create_dir() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let fs = LocalFileSystem::new();

        // New Folder creation usually creates "New Folder"
        fs.create_dir(temp_path, None)
            .expect("Failed to create directory");

        // IFileOperation is async or might take time, but here it waits.
        // However, "New Folder" might collide if running multiple times, but here it's fresh temp dir.
        let new_folder_path = temp_path.join("New Folder");
        assert!(new_folder_path.exists());
    }

    #[test]
    fn test_create_file() {
        let _com = ComGuard::new(); // create_file uses basic fs IO but keeping structure
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let fs = LocalFileSystem::new();

        let new_file_path = fs
            .create_file(temp_path, "new_file.txt")
            .expect("Failed to create file");

        assert!(new_file_path.exists());
        assert_eq!(new_file_path.file_name().unwrap(), "new_file.txt");
    }

    #[test]
    fn test_rename() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let file_path = temp_path.join("old_name.txt");
        File::create(&file_path).expect("Failed to create file");

        let fs = LocalFileSystem::new();
        fs.rename(&file_path, "new_name.txt", None)
            .expect("Failed to rename");

        assert!(!file_path.exists());
        assert!(temp_path.join("new_name.txt").exists());
    }

    #[test]
    fn test_copy_items() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let source_dir = temp_path.join("source");
        std::fs::create_dir(&source_dir).expect("Failed to create source dir");
        let file_path = source_dir.join("test_copy.txt");
        File::create(&file_path).expect("Failed to create file");

        let dest_dir = temp_path.join("dest");
        std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

        let fs = LocalFileSystem::new();
        fs.copy_items(&[file_path.clone()], &dest_dir, None)
            .expect("Failed to copy items");

        assert!(file_path.exists()); // Original should still exist
        assert!(dest_dir.join("test_copy.txt").exists());
    }

    #[test]
    fn test_move_items() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let source_dir = temp_path.join("source");
        std::fs::create_dir(&source_dir).expect("Failed to create source dir");
        let file_path = source_dir.join("test_move.txt");
        File::create(&file_path).expect("Failed to create file");

        let dest_dir = temp_path.join("dest");
        std::fs::create_dir(&dest_dir).expect("Failed to create dest dir");

        let fs = LocalFileSystem::new();
        fs.move_items(&[file_path.clone()], &dest_dir, None)
            .expect("Failed to move items");

        assert!(!file_path.exists()); // Original should be gone
        assert!(dest_dir.join("test_move.txt").exists());
    }

    #[test]
    fn test_delete_items() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let file_path = temp_path.join("test_delete.txt");
        File::create(&file_path).expect("Failed to create file");

        let fs = LocalFileSystem::new();
        fs.delete_items(&[file_path.clone()], None)
            .expect("Failed to delete items");

        // Wait a bit for async operation? IFileOperation PerformOperations is synchronous usually.
        assert!(!file_path.exists());
    }

    #[test]
    fn test_update_last_modified() {
        let _com = ComGuard::new();
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();
        let file_path = temp_path.join("test_timestamp.txt");
        File::create(&file_path).expect("Failed to create file");

        let fs = LocalFileSystem::new();

        // Define a time clearly in the past/future
        // Note: Windows FILETIME resolution is high, but SystemTime might vary.
        // Let's use SystemTime::now() + 1 hour.
        let new_time = SystemTime::now() + std::time::Duration::from_secs(3600);

        fs.update_last_modified(&file_path, new_time)
            .expect("Failed to update last modified time");

        let metadata = std::fs::metadata(&file_path).expect("Failed to get metadata");
        let modified = metadata.modified().expect("Failed to get modified time");

        // Check difference. It should be very close to new_time.
        let diff = modified
            .duration_since(new_time)
            .unwrap_or_else(|e| e.duration());

        assert!(diff.as_secs() < 2, "Time difference too large: {:?}", diff);

        // Test Directory
        let dir_path = temp_path.join("test_timestamp_dir");
        std::fs::create_dir(&dir_path).expect("Failed to create dir");

        let new_time_dir = SystemTime::now() - std::time::Duration::from_secs(3600);
        fs.update_last_modified(&dir_path, new_time_dir)
            .expect("Failed to update dir last modified time");

        let metadata_dir = std::fs::metadata(&dir_path).expect("Failed to get dir metadata");
        let modified_dir = metadata_dir
            .modified()
            .expect("Failed to get dir modified time");

        let diff_dir = modified_dir
            .duration_since(new_time_dir)
            .unwrap_or_else(|e| e.duration());

        assert!(
            diff_dir.as_secs() < 2,
            "Dir time difference too large: {:?}",
            diff_dir
        );
    }
}
