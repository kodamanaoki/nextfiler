use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use std::collections::HashSet;
use std::fs::File;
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
            if name.starts_with("__MACOSX/") || name == "__MACOSX" {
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
                last_modified: file.last_modified().and_then(zip_datetime_to_system_time),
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
        let mut entries = Vec::new();

        let target_dir = internal_path.to_string_lossy().replace('\\', "/");
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else if target_dir.ends_with('/') {
            target_dir
        } else {
            format!("{}/", target_dir)
        };

        let mut found_names = HashSet::new();

        for i in 0..archive.len() {
            let file = archive
                .by_index(i)
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let name = file.name();

            // Ignore macOS metadata
            if name.starts_with("__MACOSX/") || name == "__MACOSX" {
                continue;
            }

            if !name.starts_with(&target_prefix) {
                continue;
            }

            let relative_path = &name[target_prefix.len()..];
            if relative_path.is_empty() {
                continue;
            }

            // Extract the first component
            let (entry_name, is_dir_entry) = if let Some(idx) = relative_path.find('/') {
                // "a/b.txt" -> "a" is a directory
                // "a/" -> "a" is a directory
                (&relative_path[0..idx], true)
            } else {
                // "file.txt" in current dir
                (relative_path, file.is_dir())
            };

            if entry_name.is_empty() {
                continue;
            }

            if found_names.insert(entry_name.to_string()) {
                let full_path_in_archive = if target_prefix.is_empty() {
                    entry_name.to_string()
                } else {
                    format!("{}{}", target_prefix, entry_name)
                };

                let is_actual_dir = if is_dir_entry { true } else { file.is_dir() };

                let size = if is_actual_dir { 0 } else { file.size() };
                let compressed_size = if is_actual_dir {
                    0
                } else {
                    file.compressed_size()
                };

                entries.push(ArchiveEntry {
                    name: entry_name.to_string(),
                    path: full_path_in_archive,
                    is_dir: is_actual_dir,
                    size,
                    compressed_size,
                    last_modified: file.last_modified().and_then(zip_datetime_to_system_time),
                });
            }
        }

        // Sort: Directories first, then files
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

        let path_str = entry_path.to_string_lossy().replace('\\', "/");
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

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        let file = File::open(archive_path).map_err(AppError::Io)?;
        let mut archive =
            ZipArchive::new(file).map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let path_str = entry_path.to_string_lossy().replace('\\', "/");
        let mut file = archive
            .by_name(&path_str)
            .map_err(|e| AppError::ArchiveError(e.to_string()))?;

        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer).map_err(AppError::Io)?;

        Ok(buffer)
    }
}

fn zip_datetime_to_system_time(dt: zip::DateTime) -> Option<std::time::SystemTime> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};

    let naive_date = NaiveDate::from_ymd_opt(dt.year() as i32, dt.month() as u32, dt.day() as u32)?;
    let naive_time =
        chrono::NaiveTime::from_hms_opt(dt.hour() as u32, dt.minute() as u32, dt.second() as u32)?;
    let naive_dt = NaiveDateTime::new(naive_date, naive_time);

    // Zip has no timezone, assume UTC for stability
    match Utc.from_local_datetime(&naive_dt) {
        chrono::LocalResult::Single(dt) => Some(dt.into()),
        chrono::LocalResult::Ambiguous(dt, _) => Some(dt.into()),
        chrono::LocalResult::None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};
    use zip::DateTime;

    #[test]
    fn test_zip_datetime_conversion() {
        // 2024-01-01 12:00:00
        let dt = DateTime::from_date_and_time(2024, 1, 1, 12, 0, 0).unwrap();
        let system_time = zip_datetime_to_system_time(dt).expect("Conversion failed");

        let datetime: chrono::DateTime<chrono::Utc> = system_time.into();
        assert_eq!(datetime.year(), 2024);
        assert_eq!(datetime.month(), 1);
        assert_eq!(datetime.day(), 1);
        assert_eq!(datetime.minute(), 0);
        assert_eq!(datetime.second(), 0);
    }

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
        let content = provider
            .read_entry(&zip_path, Path::new("hello.txt"))
            .expect("Failed to read entry");
        assert_eq!(content, b"Hello World");

        let inner_content = provider
            .read_entry(&zip_path, Path::new("folder/inner.txt"))
            .expect("Failed to read inner entry");
        assert_eq!(inner_content, b"Inner");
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
}
