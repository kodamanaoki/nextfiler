//! LocalFileSystem のテストモジュール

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
