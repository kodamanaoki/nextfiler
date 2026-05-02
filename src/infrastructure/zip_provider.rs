use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use crate::infrastructure::zip_utils;
use std::collections::HashMap;
use std::fs::File;
#[cfg(feature = "file-viewer")]
use std::io::Read;
use std::path::Path;
use zip::read::ZipArchive;

#[derive(Default)]
pub struct ZipArchiveProvider;

impl ArchiveProvider for ZipArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zip"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;
        let mut entries = Vec::new();

        for i in 0..archive.len() {
            let file = archive
                .by_index(i)
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let name = file.name();

            // Ignore macOS metadata
            if zip_utils::is_macosx_metadata(name) {
                continue;
            }

            let is_dir = file.is_dir();
            let size = file.size();
            let compressed_size = file.compressed_size();

            entries.push(ArchiveEntry {
                name: name.to_string(), // ここでのnameはフルパス
                path: name.to_string(),
                is_dir,
                size,
                compressed_size,
                last_modified: file
                    .last_modified()
                    .and_then(zip_utils::zip_datetime_to_system_time),
            });
        }

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        // 1. パス正規化と検索プレフィックスの生成
        let target_dir = zip_utils::normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else if target_dir.ends_with('/') {
            target_dir
        } else {
            format!("{}/", target_dir)
        };

        // 2. 疎なメタデータの収集 (ZipArchive の借用制約を回避するため一度インデックスと基本情報を収集)
        // ZipArchive::by_index() は &mut self を要求するため、イテレータチェーン内で直接
        // ArchiveEntry を構築し続けるとライフタイム管理が複雑になる。
        let mut raw_entries = Vec::new();
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i) {
                let name = file.name().to_string();
                if !zip_utils::is_macosx_metadata(&name) && name.starts_with(&target_prefix) {
                    let last_modified = file
                        .last_modified()
                        .and_then(zip_utils::zip_datetime_to_system_time);
                    raw_entries.push((
                        name,
                        file.is_dir(),
                        file.size(),
                        file.compressed_size(),
                        last_modified,
                    ));
                }
            }
        }

        // 3. パイプライン処理: フィルタリング、相対パス解決、重複排除、エントリ構築
        let mut entries = raw_entries
            .into_iter()
            .filter_map(
                |(full_name, is_dir_entry, size, compressed_size, last_modified)| {
                    let relative_path = &full_name[target_prefix.len()..];
                    if relative_path.is_empty() {
                        return None;
                    }

                    // 最初の子要素の名前を取り出す (a/b.txt -> a)
                    if let Some(idx) = relative_path.find('/') {
                        let entry_name = &relative_path[0..idx];
                        if entry_name.is_empty() {
                            None
                        } else {
                            // idx + 1 == relative_path.len() のとき末尾が '/' だけなので明示的ディレクトリエントリ
                            // それ以外はパス途中から補完したディレクトリのため日時不明
                            let entry_last_modified = if idx + 1 == relative_path.len() {
                                last_modified
                            } else {
                                None
                            };
                            Some(ArchiveEntry {
                                name: entry_name.to_string(),
                                path: format!("{}{}", target_prefix, entry_name),
                                is_dir: true,
                                size: 0,
                                compressed_size: 0,
                                last_modified: entry_last_modified,
                            })
                        }
                    } else {
                        // 直下のファイルまたは明示的なディレクトリ
                        Some(ArchiveEntry {
                            name: relative_path.to_string(),
                            path: full_name,
                            is_dir: is_dir_entry,
                            size,
                            compressed_size,
                            last_modified,
                        })
                    }
                },
            )
            // 4. 重複排除 (同一名のエントリを統合; 明示的エントリの last_modified を優先)
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        if acc[pos].last_modified.is_none() && entry.last_modified.is_some() {
                            acc[pos].last_modified = entry.last_modified;
                        }
                    } else {
                        seen.insert(entry.name.clone(), acc.len());
                        acc.push(entry);
                    }
                    (seen, acc)
                },
            )
            .1;

        // 5. ソート: ディレクトリ優先、その後名前順
        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let file = match File::open(archive_path) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut archive = match ZipArchive::new(file) {
            Ok(a) => a,
            Err(_) => return false,
        };

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return true;
        }

        // 1. 完全一致チェック
        if archive.by_name(&path_str).is_ok() {
            return true;
        }

        // 2. ディレクトリとしてのチェック（/を付与してチェック）
        let dir_path = if path_str.ends_with('/') {
            path_str.clone()
        } else {
            format!("{}/", path_str)
        };

        if archive.by_name(&dir_path).is_ok() {
            return true;
        }

        // 3. 暗黙的ディレクトリのチェック（サブエントリがあるか）
        // 大きなアーカイブでは遅い可能性があるが、正確性のために全走査
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i)
                && file.name().starts_with(&dir_path)
            {
                return true;
            }
        }

        false
    }

    #[cfg(feature = "file-viewer")]
    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let path_str = zip_utils::normalize_path(&entry_path.to_string_lossy());
        let mut file = archive
            .by_name(&path_str)
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer).map_err(AppError::Io)?;

        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_zip_provider_integration() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("test.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        // Use Stored (no compression) for simplicity and speed
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"Hello World").unwrap();

        // Add directory
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/inner.txt", options).unwrap();
        zip.write_all(b"Inner").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider;

        // list_entries
        let entries = provider
            .list_entries(&zip_path)
            .expect("Failed to list entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/"));

        // exists
        assert!(provider.exists(&zip_path, Path::new("hello.txt")));
        assert!(provider.exists(&zip_path, Path::new("folder")));
        assert!(provider.exists(&zip_path, Path::new("folder/inner.txt")));
        assert!(!provider.exists(&zip_path, Path::new("nonexistent")));

        // list_directory
        let root_dir_entries = provider
            .list_directory(&zip_path, Path::new(""))
            .expect("Failed to list root directory");
        assert!(root_dir_entries.iter().any(|e| e.name == "hello.txt"));
        assert!(root_dir_entries.iter().any(|e| e.name == "folder"));
        assert_eq!(root_dir_entries.len(), 2);

        let sub_dir_entries = provider
            .list_directory(&zip_path, Path::new("folder"))
            .expect("Failed to list sub directory");
        assert!(sub_dir_entries.iter().any(|e| e.name == "inner.txt"));
        assert_eq!(sub_dir_entries.len(), 1);

        // read_entry
        #[cfg(feature = "file-viewer")]
        {
            let content = provider
                .read_entry(&zip_path, Path::new("hello.txt"))
                .expect("Failed to read entry");
            assert_eq!(content, b"Hello World");

            let inner_content = provider
                .read_entry(&zip_path, Path::new("folder/inner.txt"))
                .expect("Failed to read inner entry");
            assert_eq!(inner_content, b"Inner");
        }
    }

    #[test]
    fn test_zip_provider_implicit_directories() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file WITHOUT explicit directory entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Add file with path "a/b/c.txt" without adding "a/" or "a/b/"
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider;

        // exists
        assert!(
            provider.exists(&zip_path, Path::new("a")),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b")),
            "Implicit dir 'a/b' should exist"
        );
        assert!(
            provider.exists(&zip_path, Path::new("a/b/c.txt")),
            "File 'a/b/c.txt' should exist"
        );

        // list_directory - root
        let root_entries = provider.list_directory(&zip_path, Path::new("")).unwrap();
        assert_eq!(root_entries.len(), 1);
        assert_eq!(root_entries[0].name, "a");
        assert!(root_entries[0].is_dir);

        // list_directory - a
        let a_entries = provider.list_directory(&zip_path, Path::new("a")).unwrap();
        assert_eq!(a_entries.len(), 1);
        assert_eq!(a_entries[0].name, "b");
        assert!(a_entries[0].is_dir);

        // list_directory - a/b
        let ab_entries = provider
            .list_directory(&zip_path, Path::new("a/b"))
            .unwrap();
        assert_eq!(ab_entries.len(), 1);
        assert_eq!(ab_entries[0].name, "c.txt");
        assert!(!ab_entries[0].is_dir);
    }

    #[test]
    fn test_zip_provider_macosx_filtering() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        // Create a temporary zip file with __MACOSX entries
        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("macosx.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        // Regular entries
        zip.start_file("readme.txt", options).unwrap();
        zip.write_all(b"hello").unwrap();
        zip.add_directory("data/", options).unwrap();
        zip.start_file("data/config.json", options).unwrap();
        zip.write_all(b"{}").unwrap();

        // __MACOSX entries
        zip.add_directory("__MACOSX/", options).unwrap();
        zip.start_file("__MACOSX/._readme.txt", options).unwrap();
        zip.write_all(b"metadata").unwrap();
        zip.add_directory("__MACOSX/data/", options).unwrap();
        zip.start_file("__MACOSX/data/._config.json", options)
            .unwrap();
        zip.write_all(b"metadata").unwrap();

        zip.finish().unwrap();

        // Test Provider
        let provider = ZipArchiveProvider;

        // 1. list_entries should not contain __MACOSX
        let all_entries = provider.list_entries(&zip_path).unwrap();
        for entry in &all_entries {
            assert!(
                !entry.path.starts_with("__MACOSX/") && entry.path != "__MACOSX",
                "list_entries should filter out __MACOSX: {}",
                entry.path
            );
        }
        assert!(all_entries.iter().any(|e| e.path == "readme.txt"));
        assert!(all_entries.iter().any(|e| e.path == "data/"));

        // 2. list_directory (root) should not contain __MACOSX
        let root_entries = provider.list_directory(&zip_path, Path::new("")).unwrap();
        for entry in &root_entries {
            assert!(
                entry.name != "__MACOSX",
                "list_directory (root) should filter out __MACOSX"
            );
        }
        assert_eq!(root_entries.len(), 2); // readme.txt, data
        assert!(root_entries.iter().any(|e| e.name == "readme.txt"));
        assert!(root_entries.iter().any(|e| e.name == "data"));
    }

    #[test]
    fn test_zip_provider_last_modified_in_list_directory() {
        use std::fs;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("dated.zip");
        let file = fs::File::create(&zip_path).unwrap();

        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);

        zip.add_directory("subdir/", options).unwrap();
        zip.start_file("subdir/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.start_file("root.txt", options).unwrap();
        zip.write_all(b"root").unwrap();

        zip.finish().unwrap();

        let provider = ZipArchiveProvider;
        let entries = provider
            .list_directory(&zip_path, Path::new(""))
            .expect("list_directory failed");

        let dir_entry = entries.iter().find(|e| e.name == "subdir").unwrap();
        assert!(
            dir_entry.last_modified.is_some(),
            "explicit directory entry should have last_modified"
        );

        let file_entry = entries.iter().find(|e| e.name == "root.txt").unwrap();
        assert!(
            file_entry.last_modified.is_some(),
            "file entry should have last_modified"
        );
    }
}
