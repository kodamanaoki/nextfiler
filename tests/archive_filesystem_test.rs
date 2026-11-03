use nextfiler::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use nextfiler::domain::error::AppError;
use nextfiler::domain::file_system::collect_directory;
use nextfiler::domain::{FileSystem, FileType};
use nextfiler::infrastructure::archive_filesystem::ArchiveFileSystem;
use nextfiler::infrastructure::zip_provider::ZipArchiveProvider;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use zip::write::FileOptions;

struct MockArchiveProvider {
    entries: Vec<ArchiveEntry>,
}

impl ArchiveProvider for MockArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    fn list_entries(
        &self,
        _archive_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        Ok(self.entries.clone())
    }

    fn list_directory(
        &self,
        _archive_path: &Path,
        internal_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let path_str = internal_path.to_string_lossy().replace('\\', "/");
        let path_str = if path_str.ends_with('/') && path_str.len() > 1 {
            path_str[..path_str.len() - 1].to_string()
        } else {
            path_str
        };

        if path_str == "error" {
            return Err(AppError::ArchiveError("Mock error".to_string().into()));
        }

        let filtered = self
            .entries
            .iter()
            .filter(|e| {
                if path_str.is_empty() || path_str == "." || path_str == "/" {
                    // Look for the entries directly under the root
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

    fn exists(
        &self,
        _archive_path: &Path,
        entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let path_str = if path_str.ends_with('/') && path_str.len() > 1 {
            path_str[..path_str.len() - 1].to_string()
        } else {
            path_str
        };

        Ok(self.entries.iter().any(|e| {
            let e_normalized = e.path.replace('\\', "/");
            let e_normalized = if e_normalized.ends_with('/') && e_normalized.len() > 1 {
                &e_normalized[..e_normalized.len() - 1]
            } else {
                &e_normalized
            };
            e_normalized == path_str
        }) || path_str.is_empty()
            || path_str == "."
            || path_str == "/")
    }

    fn read_entry(
        &self,
        _archive_path: &Path,
        _entry_path: &Path,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        Ok(vec![])
    }
}

#[test]
fn test_archive_fs_read_only_ops() {
    let provider = Arc::new(MockArchiveProvider { entries: vec![] });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    assert!(fs.as_writable().is_none());
    assert!(fs.as_compressible().is_none());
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
    let root_items = collect_directory(&fs, Path::new("")).expect("Failed to list root");
    // items include ".." + "file1.txt" + "dir1"
    assert_eq!(root_items.len(), 3);
    assert!(root_items.iter().any(|i| i.name == ".."));
    assert!(root_items.iter().any(|i| i.name == "file1.txt"));
    assert!(root_items.iter().any(|i| i.name == "dir1"));

    // Subdir list
    let sub_items = collect_directory(&fs, Path::new("dir1")).expect("Failed to list dir1");
    // items include ".." + "file2.txt"
    assert_eq!(sub_items.len(), 2);
    assert!(sub_items.iter().any(|i| i.name == ".."));
    assert!(sub_items.iter().any(|i| i.name == "file2.txt"));
}

#[test]
fn test_archive_fs_nested_archive_is_typed_as_archive() {
    // An archive inside an archive (e.g. inner.zip inside outer.zip) must be classified as
    // FileType::Archive, as on the physical file system, and be enterable with Enter.
    let entries = vec![
        ArchiveEntry {
            name: "inner.zip".to_string(),
            path: "inner.zip".to_string(),
            is_dir: false,
            size: 100,
            compressed_size: 50,
            last_modified: None,
        },
        ArchiveEntry {
            name: "readme.txt".to_string(),
            path: "readme.txt".to_string(),
            is_dir: false,
            size: 5,
            compressed_size: 5,
            last_modified: None,
        },
    ];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("outer.zip"), provider);

    let items = collect_directory(&fs, Path::new("")).expect("list root");
    let inner = items
        .iter()
        .find(|i| i.name == "inner.zip")
        .expect("inner.zip present");
    assert_eq!(inner.file_type, FileType::Archive);

    let txt = items
        .iter()
        .find(|i| i.name == "readme.txt")
        .expect("readme.txt present");
    assert_eq!(txt.file_type, FileType::File);

    // get_item must also judge it as Archive in the same way.
    let inner_item = fs.get_item(Path::new("inner.zip")).expect("get inner.zip");
    assert_eq!(inner_item.file_type, FileType::Archive);
}

#[test]
fn test_archive_fs_get_item() {
    // get_item reflects the size / last_modified of the enumerated ArchiveEntry (#1009).
    // This is the basis for the size of FILEDESCRIPTORW being filled in when a virtual file is
    // dragged or put on the clipboard.
    let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let entries = vec![ArchiveEntry {
        name: "file1.txt".to_string(),
        path: "file1.txt".to_string(),
        is_dir: false,
        size: 100,
        compressed_size: 50,
        last_modified: Some(mtime),
    }];
    let provider = Arc::new(MockArchiveProvider { entries });
    let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

    // Existing item
    let item = fs
        .get_item(Path::new("file1.txt"))
        .expect("Failed to get item");
    assert_eq!(item.name, "file1.txt");
    assert_eq!(item.file_type, FileType::File);
    // The size and modification time must not be fixed at 0 / None; the entry's values are
    // returned.
    assert_eq!(item.size, 100);
    assert_eq!(item.last_modified, Some(mtime));

    // get_item and list_directory must agree on the same entry.
    let listed = collect_directory(&fs, Path::new("")).expect("list root");
    let listed_file = listed
        .iter()
        .find(|i| i.name == "file1.txt")
        .expect("file1.txt present");
    assert_eq!(item.size, listed_file.size);
    assert_eq!(item.last_modified, listed_file.last_modified);

    // Parent item (".." stays 0 / None as before)
    let parent = fs.get_item(Path::new("..")).expect("Failed to get parent");
    assert_eq!(parent.name, "..");
    assert_eq!(parent.file_type, FileType::ParentDir);
    assert_eq!(parent.size, 0);
    assert_eq!(parent.last_modified, None);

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
    let items = collect_directory(&fs, Path::new("dir1/")).expect("Failed to list dir1/");
    assert!(items.iter().any(|i| i.name == "file2.txt"));

    // List with backslash
    let items_bs = collect_directory(&fs, Path::new("dir1\\")).expect("Failed to list dir1\\");
    assert!(items_bs.iter().any(|i| i.name == "file2.txt"));
}

// ── Phase 6: ArchiveFileSystem + ZipArchiveProvider round-trip tests ──────────

fn make_test_zip(zip_path: &Path) {
    let file = std::fs::File::create(zip_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

    zip.start_file("readme.txt", opts).unwrap();
    zip.write_all(b"hello").unwrap();

    zip.add_directory("folder/", opts).unwrap();
    zip.start_file("folder/inner.txt", opts).unwrap();
    zip.write_all(b"world").unwrap();

    zip.finish().unwrap();
}

#[test]
fn test_archive_fs_with_zip_provider_list_root() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    make_test_zip(&zip_path);

    let provider = Arc::new(ZipArchiveProvider::default());
    let fs = ArchiveFileSystem::new(zip_path, provider);

    let items = collect_directory(&fs, Path::new("")).expect("list root");
    // ".." + "folder" + "readme.txt"
    assert_eq!(items.len(), 3);
    assert!(
        items
            .iter()
            .any(|i| i.name == ".." && i.file_type == FileType::ParentDir)
    );
    assert!(
        items
            .iter()
            .any(|i| i.name == "readme.txt" && i.file_type == FileType::File)
    );
    assert!(
        items
            .iter()
            .any(|i| i.name == "folder" && i.file_type == FileType::Directory)
    );
}

#[test]
fn test_archive_fs_with_zip_provider_list_subdir() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    make_test_zip(&zip_path);

    let provider = Arc::new(ZipArchiveProvider::default());
    let fs = ArchiveFileSystem::new(zip_path, provider);

    let items = collect_directory(&fs, Path::new("folder")).expect("list folder");
    // ".." + "inner.txt"
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.name == ".."));
    assert!(
        items
            .iter()
            .any(|i| i.name == "inner.txt" && i.file_type == FileType::File)
    );
}

#[test]
fn test_archive_fs_with_zip_provider_exists() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    make_test_zip(&zip_path);

    let provider = Arc::new(ZipArchiveProvider::default());
    let fs = ArchiveFileSystem::new(zip_path, provider);

    assert!(fs.exists(Path::new("readme.txt")));
    assert!(fs.exists(Path::new("folder")));
    assert!(fs.exists(Path::new("folder/inner.txt")));
    assert!(fs.exists(Path::new(""))); // root always exists
    assert!(!fs.exists(Path::new("nonexistent.txt")));
}

#[test]
fn test_archive_fs_with_zip_provider_nested_subdirs() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("nested.zip");

    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a/b/c.txt", opts).unwrap();
        zip.write_all(b"deep").unwrap();
        zip.finish().unwrap();
    }

    let provider = Arc::new(ZipArchiveProvider::default());
    let fs = ArchiveFileSystem::new(zip_path, provider);

    // Root: ".." + "a"
    let root = collect_directory(&fs, Path::new("")).expect("list root");
    assert!(
        root.iter()
            .any(|i| i.name == "a" && i.file_type == FileType::Directory)
    );

    // a: ".." + "b"
    let a = collect_directory(&fs, Path::new("a")).expect("list a");
    assert!(
        a.iter()
            .any(|i| i.name == "b" && i.file_type == FileType::Directory)
    );

    // a/b: ".." + "c.txt"
    let ab = collect_directory(&fs, Path::new("a/b")).expect("list a/b");
    assert!(
        ab.iter()
            .any(|i| i.name == "c.txt" && i.file_type == FileType::File)
    );
}

#[test]
fn test_archive_fs_open_read_returns_entry_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    make_test_zip(&zip_path);

    let provider = Arc::new(ZipArchiveProvider::default());
    let fs = ArchiveFileSystem::new(zip_path, provider);

    // To open a nested archive, open_read returns the byte sequence of the entry.
    let mut reader = fs.open_read(Path::new("readme.txt")).expect("open_read");
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).expect("read_to_end");
    assert_eq!(buf, b"hello");
}

/// Generates the byte sequence of a `.tar.gz` containing `hello.txt` = `nested!`.
fn make_inner_tar_gz() -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let content = b"nested!";
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "hello.txt", &content[..])
            .unwrap();
        builder.finish().unwrap();
    }
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar_bytes).unwrap();
    gz.finish().unwrap()
}

#[test]
fn test_nested_tar_gz_opens_when_extension_preserved() {
    use nextfiler::infrastructure::tar_provider::TarArchiveProvider;

    // Store inner.tar.gz inside outer.zip.
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("outer.zip");
    let inner_bytes = make_inner_tar_gz();
    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("inner.tar.gz", opts).unwrap();
        zip.write_all(&inner_bytes).unwrap();
        zip.finish().unwrap();
    }

    // Same as the router: take the bytes of the inner archive out of the zip.
    let outer = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));
    let mut reader = outer
        .open_read(Path::new("inner.tar.gz"))
        .expect("open_read");
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut reader, &mut buf).expect("read inner");
    assert_eq!(buf, inner_bytes);

    let tar_provider = Arc::new(TarArchiveProvider);

    // If it is written out under a name that preserves the extension, the tar.gz decoder is
    // selected and it can be opened.
    let named = dir.path().join("inner.tar.gz");
    std::fs::write(&named, &buf).unwrap();
    let inner_fs = ArchiveFileSystem::new(named, tar_provider.clone());
    let items = collect_directory(&inner_fs, Path::new("")).expect("list inner");
    assert!(items.iter().any(|i| i.name == "hello.txt"));

    // Under a name that lost the extension the decoder cannot be selected and it cannot be opened
    // (the basis of the fix, turned into a regression test).
    let unnamed = dir.path().join("tmpNoExt");
    std::fs::write(&unnamed, &buf).unwrap();
    let bad_fs = ArchiveFileSystem::new(unnamed, tar_provider);
    assert!(collect_directory(&bad_fs, Path::new("")).is_err());
}
