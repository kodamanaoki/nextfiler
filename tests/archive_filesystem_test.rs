use nextfiler::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use nextfiler::domain::error::AppError;
use nextfiler::domain::{FileSystem, FileType};
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct MockArchiveProvider {
    entries: Vec<ArchiveEntry>,
}

impl ArchiveProvider for MockArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    fn list_entries(&self, _archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(self.entries.clone())
    }

    fn list_directory(
        &self,
        _archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = internal_path.to_string_lossy().replace('\\', "/");
        let path_str = if path_str.ends_with('/') && path_str.len() > 1 {
            path_str[..path_str.len() - 1].to_string()
        } else {
            path_str
        };

        if path_str == "error" {
            return Err(AppError::ArchiveError("Mock error".to_string()));
        }

        let filtered = self
            .entries
            .iter()
            .filter(|e| {
                if path_str.is_empty() || path_str == "." || path_str == "/" {
                    // ルート直下のエントリを探す
                    !e.path.contains('/') && !e.path.contains('\\')
                } else {
                    let prefix = format!("{}/", path_str);
                    e.path.starts_with(&prefix)
                        && !e.path[prefix.len()..].contains('/')
                        && !e.path[prefix.len()..].contains('\\')
                }
            })
            .cloned()
            .collect();
        Ok(filtered)
    }

    fn exists(&self, _archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = if path_str.ends_with('/') && path_str.len() > 1 {
            path_str[..path_str.len() - 1].to_string()
        } else {
            path_str
        };

        self.entries.iter().any(|e| {
            let e_normalized = e.path.replace('\\', "/");
            let e_normalized = if e_normalized.ends_with('/') && e_normalized.len() > 1 {
                &e_normalized[..e_normalized.len() - 1]
            } else {
                &e_normalized
            };
            e_normalized == path_str
        }) || path_str.is_empty()
            || path_str == "."
            || path_str == "/"
    }

    fn read_entry(&self, _archive_path: &Path, _entry_path: &Path) -> Result<Vec<u8>, AppError> {
        Ok(vec![])
    }
}

#[test]
fn test_archive_fs_read_only_ops() {
    let provider = Arc::new(MockArchiveProvider { entries: vec![] });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    let path = Path::new("test");
    assert!(fs.create_dir(path, None).is_err());
    assert!(fs.create_file(path, "new.txt").is_err());
    assert!(fs.rename(path, "renamed", None).is_err());
    assert!(
        fs.delete_items(&[path.to_path_buf()], None, None, None)
            .is_err()
    );
    assert!(
        fs.copy_items(&[path.to_path_buf()], Path::new("dest"), None, None, None)
            .is_err()
    );
    assert!(
        fs.move_items(&[path.to_path_buf()], Path::new("dest"), None, None, None)
            .is_err()
    );
    assert!(fs.duplicate_item(path, "copy", None).is_err());
    assert!(
        fs.update_last_modified(path, std::time::SystemTime::now())
            .is_err()
    );
    assert!(
        fs.compress_items(
            &[path.to_path_buf()],
            Path::new("dest.zip"),
            None,
            None,
            None
        )
        .is_err()
    );
    assert!(
        fs.extract_items(path, Path::new("dest"), None, None, None)
            .is_err()
    );
    assert!(fs.set_attributes(path, 0).is_err());
}

#[test]
fn test_archive_fs_list_directory() {
    let entries = vec![
        ArchiveEntry {
            name: "file1.txt".to_string(),
            path: "file1.txt".to_string(),
            is_dir: false,
            size: 100,
            compressed_size: 50,
            last_modified: None,
        },
        ArchiveEntry {
            name: "dir1".to_string(),
            path: "dir1".to_string(),
            is_dir: true,
            size: 0,
            compressed_size: 0,
            last_modified: None,
        },
        ArchiveEntry {
            name: "file2.txt".to_string(),
            path: "dir1/file2.txt".to_string(),
            is_dir: false,
            size: 200,
            compressed_size: 100,
            last_modified: None,
        },
    ];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    // Root list
    let root_items = fs
        .list_directory(Path::new(""))
        .expect("Failed to list root");
    // items include ".." + "file1.txt" + "dir1"
    assert_eq!(root_items.len(), 3);
    assert!(root_items.iter().any(|i| i.name == ".."));
    assert!(root_items.iter().any(|i| i.name == "file1.txt"));
    assert!(root_items.iter().any(|i| i.name == "dir1"));

    // Subdir list
    let sub_items = fs
        .list_directory(Path::new("dir1"))
        .expect("Failed to list dir1");
    // items include ".." + "file2.txt"
    assert_eq!(sub_items.len(), 2);
    assert!(sub_items.iter().any(|i| i.name == ".."));
    assert!(sub_items.iter().any(|i| i.name == "file2.txt"));
}

#[test]
fn test_archive_fs_get_item() {
    let entries = vec![ArchiveEntry {
        name: "file1.txt".to_string(),
        path: "file1.txt".to_string(),
        is_dir: false,
        size: 100,
        compressed_size: 50,
        last_modified: None,
    }];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    // Existing item
    let item = fs
        .get_item(Path::new("file1.txt"))
        .expect("Failed to get item");
    assert_eq!(item.name, "file1.txt");
    assert_eq!(item.file_type, FileType::File);

    // Parent item
    let parent = fs.get_item(Path::new("..")).expect("Failed to get parent");
    assert_eq!(parent.name, "..");
    assert_eq!(parent.file_type, FileType::ParentDir);

    // Non-existent item
    assert!(fs.get_item(Path::new("nonexistent")).is_err());
}

#[test]
fn test_archive_fs_exists_variations() {
    let entries = vec![
        ArchiveEntry {
            name: "file1.txt".to_string(),
            path: "file1.txt".to_string(),
            is_dir: false,
            size: 100,
            compressed_size: 50,
            last_modified: None,
        },
        ArchiveEntry {
            name: "dir1".to_string(),
            path: "dir1".to_string(),
            is_dir: true,
            size: 0,
            compressed_size: 0,
            last_modified: None,
        },
    ];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    assert!(fs.exists(Path::new("file1.txt")));
    assert!(fs.exists(Path::new("dir1")));
    assert!(fs.exists(Path::new(".")));
    assert!(fs.exists(Path::new("")));
    assert!(fs.exists(Path::new("/")));

    // Windows style path separators might be passed
    assert!(fs.exists(Path::new("dir1\\")));
    assert!(!fs.exists(Path::new("nonexistent")));
}

#[test]
fn test_archive_fs_list_directory_with_trailing_slash() {
    let entries = vec![
        ArchiveEntry {
            name: "dir1".to_string(),
            path: "dir1".to_string(),
            is_dir: true,
            size: 0,
            compressed_size: 0,
            last_modified: None,
        },
        ArchiveEntry {
            name: "file2.txt".to_string(),
            path: "dir1/file2.txt".to_string(),
            is_dir: false,
            size: 200,
            compressed_size: 100,
            last_modified: None,
        },
    ];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    // List with trailing slash
    let items = fs
        .list_directory(Path::new("dir1/"))
        .expect("Failed to list dir1/");
    assert!(items.iter().any(|i| i.name == "file2.txt"));

    // List with backslash
    let items_bs = fs
        .list_directory(Path::new("dir1\\"))
        .expect("Failed to list dir1\\");
    assert!(items_bs.iter().any(|i| i.name == "file2.txt"));
}
