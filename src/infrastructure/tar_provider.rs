use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::time::{Duration, SystemTime};
use xz2::read::XzDecoder;

#[derive(Default)]
pub struct TarArchiveProvider;

fn normalize_path(name: &str) -> String {
    name.replace('\\', "/").trim_end_matches('/').to_string()
}

fn ext_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_lowercase();
    for ext in ["tar.gz", "tar.bz2", "tar.xz", "tar.zst", "tar.lz4"] {
        if name.ends_with(&format!(".{ext}")) {
            return Some(ext.to_string());
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
}

fn open_tar(archive_path: &Path) -> Result<tar::Archive<Box<dyn std::io::Read>>, AppError> {
    let ext = ext_of(archive_path)
        .ok_or_else(|| AppError::ArchiveError("Unknown archive extension".to_string()))?;
    let file = File::open(archive_path).map_err(AppError::Io)?;
    let reader: Box<dyn std::io::Read> = match ext.as_str() {
        "tar" => Box::new(file),
        "tar.gz" | "tgz" => Box::new(GzDecoder::new(file)),
        "tar.bz2" | "tbz2" => Box::new(BzDecoder::new(file)),
        "tar.xz" | "txz" => Box::new(XzDecoder::new(file)),
        "tar.zst" => Box::new(zstd::Decoder::new(file).map_err(AppError::Io)?),
        "tar.lz4" | "tlz4" => Box::new(lz4_flex::frame::FrameDecoder::new(file)),
        _ => {
            return Err(AppError::ArchiveError(format!(
                "Unsupported extension: {ext}"
            )));
        }
    };
    Ok(tar::Archive::new(reader))
}

impl ArchiveProvider for TarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &[
            "tar", "tar.gz", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz", "tar.zst", "tar.lz4",
            "tlz4",
        ]
    }

    // デフォルト実装は path.extension() で単一拡張子しか見ないため複合拡張子用にオーバーライド
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let file_name = file_name.to_lowercase();
        self.supported_extensions()
            .iter()
            .any(|ext| file_name.ends_with(&format!(".{ext}")))
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let mut archive = open_tar(archive_path)?;
        let mut entries = Vec::new();

        for entry in archive
            .entries()
            .map_err(|e| AppError::ArchiveError(e.to_string()))?
        {
            let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let path = entry
                .path()
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let name = normalize_path(&path.to_string_lossy());
            if name.is_empty() {
                continue;
            }
            let is_dir = entry.header().entry_type().is_dir();
            let size = entry.header().size().unwrap_or(0);
            let last_modified = entry
                .header()
                .mtime()
                .ok()
                .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));

            entries.push(ArchiveEntry {
                name: name.clone(),
                path: name,
                is_dir,
                size,
                compressed_size: 0, // tar は全体圧縮のためエントリ単位の圧縮サイズなし
                last_modified,
            });
        }

        Ok(entries)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let mut archive = open_tar(archive_path)?;

        let target_dir = normalize_path(&internal_path.to_string_lossy());
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let mut raw_entries: Vec<(String, bool, u64, Option<SystemTime>)> = Vec::new();
        for entry in archive
            .entries()
            .map_err(|e| AppError::ArchiveError(e.to_string()))?
        {
            let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let path = entry
                .path()
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            let name = normalize_path(&path.to_string_lossy());
            if name.is_empty() {
                continue;
            }
            if !target_prefix.is_empty() && !name.starts_with(&target_prefix) {
                continue;
            }
            let is_dir = entry.header().entry_type().is_dir();
            let size = entry.header().size().unwrap_or(0);
            let last_modified = entry
                .header()
                .mtime()
                .ok()
                .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
            raw_entries.push((name, is_dir, size, last_modified));
        }

        let mut entries = raw_entries
            .into_iter()
            .filter_map(|(full_path, is_dir_entry, size, last_modified)| {
                let relative_path = &full_path[target_prefix.len()..];
                if relative_path.is_empty() {
                    return None;
                }

                if let Some(idx) = relative_path.find('/') {
                    let entry_name = &relative_path[0..idx];
                    if entry_name.is_empty() {
                        None
                    } else {
                        Some(ArchiveEntry {
                            name: entry_name.to_string(),
                            path: format!("{}{}", target_prefix, entry_name),
                            is_dir: true,
                            size: 0,
                            compressed_size: 0,
                            last_modified: None,
                        })
                    }
                } else {
                    Some(ArchiveEntry {
                        name: relative_path.to_string(),
                        path: full_path,
                        is_dir: is_dir_entry,
                        size,
                        compressed_size: 0,
                        last_modified,
                    })
                }
            })
            .fold(
                (HashMap::<String, usize>::new(), Vec::<ArchiveEntry>::new()),
                |(mut seen, mut acc), entry| {
                    if let Some(&pos) = seen.get(&entry.name) {
                        // 暗黙ディレクトリが先に登録された場合、明示エントリの日時で補完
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

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let mut archive = match open_tar(archive_path) {
            Ok(a) => a,
            Err(_) => return false,
        };

        let path_str = normalize_path(&entry_path.to_string_lossy());
        if path_str.is_empty() {
            return true;
        }

        let dir_prefix = format!("{}/", path_str);

        let Ok(entries_iter) = archive.entries() else {
            return false;
        };
        for entry in entries_iter {
            let Ok(entry) = entry else { continue };
            let Ok(entry_path) = entry.path() else {
                continue;
            };
            let name = normalize_path(&entry_path.to_string_lossy());
            if name == path_str || name.starts_with(&dir_prefix) {
                return true;
            }
        }

        false
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, u64::MAX)
    }

    /// tar ヘッダーの申告サイズは見ずに、展開するバイト数そのものを `limit` で抑える（#1091）。
    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
    ) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, limit)
    }
}

/// エントリ内容を先頭 `limit` バイトまで読む。`read_entry` / `read_entry_bounded` の実体。
fn read_entry_limited(
    archive_path: &Path,
    entry_path: &Path,
    limit: u64,
) -> Result<Vec<u8>, AppError> {
    let mut archive = open_tar(archive_path)?;
    let path_str = normalize_path(&entry_path.to_string_lossy());

    for entry in archive
        .entries()
        .map_err(|e| AppError::ArchiveError(e.to_string()))?
    {
        let entry = entry.map_err(|e| AppError::ArchiveError(e.to_string()))?;
        let name = {
            let p = entry
                .path()
                .map_err(|e| AppError::ArchiveError(e.to_string()))?;
            normalize_path(&p.to_string_lossy())
        };
        if name == path_str {
            return read_prefix(entry, limit);
        }
    }

    Err(AppError::ArchiveError(format!(
        "Entry not found: {path_str}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    const TEST_MTIME: u64 = 1_700_000_000;

    fn make_raw_tar() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"Hello World";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(TEST_MTIME);
        header.set_cksum();
        builder
            .append_data(&mut header, "hello.txt", &data[..])
            .unwrap();

        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    fn make_raw_tar_implicit_dirs() -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());

        let data = b"content";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "a/b/c.txt", &data[..])
            .unwrap();

        builder.into_inner().unwrap()
    }

    fn create_tar_gz(path: &Path, raw_tar: &[u8]) {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_bz2(path: &Path, raw_tar: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_xz(path: &Path, raw_tar: &[u8]) {
        use xz2::write::XzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = XzEncoder::new(file, 6);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_zst(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = zstd::Encoder::new(file, 0).unwrap();
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    fn create_tar_lz4(path: &Path, raw_tar: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = lz4_flex::frame::FrameEncoder::new(file);
        enc.write_all(raw_tar).unwrap();
        enc.finish().unwrap();
    }

    /// 上限を超えるエントリは先頭 `limit` バイトだけ返す（#1091）。
    ///
    /// tar は非圧縮の連結だが、外側の gz/xz/zst 等の展開は上限で止まる。ここではエントリの
    /// 切り出しが上限どおりであることを確認する（境界そのものの検証は
    /// `gz_provider` / `zip_provider` の「末尾を壊した入力」テストが担う）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("prefix.tar.gz");

        let payload: Vec<u8> = std::iter::repeat_n(b'k', 8192).collect();
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.bin", &payload[..])
            .unwrap();
        create_tar_gz(&archive_path, &builder.into_inner().unwrap());

        let provider = TarArchiveProvider;
        let prefix = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 100)
            .expect("Failed to read entry");
        assert_eq!(prefix, &payload[..100]);

        // 上限がエントリ全体より大きければ切り詰めない。
        let whole = provider
            .read_entry_bounded(&archive_path, Path::new("big.bin"), 1 << 20)
            .expect("Failed to read entry");
        assert_eq!(whole, payload);
    }

    #[test]
    fn test_tar_gz_integration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;

        // list_entries
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir)
        );

        // exists
        assert!(provider.exists(&archive_path, Path::new("hello.txt")));
        assert!(provider.exists(&archive_path, Path::new("folder")));
        assert!(provider.exists(&archive_path, Path::new("folder/inner.txt")));
        assert!(!provider.exists(&archive_path, Path::new("nonexistent")));

        // list_directory (root)
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .expect("list root");
        assert_eq!(root.len(), 2);
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));

        // list_directory (subfolder)
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"))
            .expect("list folder");
        assert_eq!(sub.len(), 1);
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));

        // read_entry
        #[cfg(feature = "file-viewer")]
        {
            let content = provider
                .read_entry(&archive_path, Path::new("hello.txt"))
                .expect("read hello.txt");
            assert_eq!(content, b"Hello World");

            let inner = provider
                .read_entry(&archive_path, Path::new("folder/inner.txt"))
                .expect("read inner.txt");
            assert_eq!(inner, b"Inner");
        }
    }

    #[test]
    fn test_tgz_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tgz");
        create_tar_gz(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
    }

    #[test]
    fn test_tar_bz2() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.bz2");
        create_tar_bz2(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/inner.txt"));
    }

    #[test]
    fn test_tbz2_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tbz2");
        create_tar_bz2(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
    }

    #[test]
    fn test_tar_xz() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.xz");
        create_tar_xz(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/inner.txt"));
    }

    #[test]
    fn test_txz_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.txz");
        create_tar_xz(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
    }

    #[test]
    fn test_tar_zst() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.zst");
        create_tar_zst(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/inner.txt"));
    }

    #[test]
    fn test_implicit_directories() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;

        assert!(
            provider.exists(&archive_path, Path::new("a")),
            "Implicit dir 'a' should exist"
        );
        assert!(
            provider.exists(&archive_path, Path::new("a/b")),
            "Implicit dir 'a/b' should exist"
        );
        assert!(provider.exists(&archive_path, Path::new("a/b/c.txt")));

        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(root.len(), 1);
        assert_eq!(root[0].name, "a");
        assert!(root[0].is_dir);

        let a = provider
            .list_directory(&archive_path, Path::new("a"))
            .unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].name, "b");
        assert!(a[0].is_dir);

        let ab = provider
            .list_directory(&archive_path, Path::new("a/b"))
            .unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].name, "c.txt");
        assert!(!ab[0].is_dir);
    }

    #[test]
    fn test_tar_lz4() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.lz4");
        create_tar_lz4(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
        assert!(entries.iter().any(|e| e.name == "folder/inner.txt"));
    }

    #[test]
    fn test_tlz4_extension() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tlz4");
        create_tar_lz4(&archive_path, &make_raw_tar());

        let provider = TarArchiveProvider;
        assert!(provider.supports(&archive_path));
        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt"));
    }

    #[test]
    fn test_tar_plain_integration() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar");
        let raw = make_raw_tar();
        std::fs::write(&archive_path, &raw).unwrap();

        let provider = TarArchiveProvider;

        assert!(provider.supports(&archive_path));

        let entries = provider.list_entries(&archive_path).expect("list_entries");
        assert!(entries.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(entries.iter().any(|e| e.name == "folder" && e.is_dir));
        assert!(
            entries
                .iter()
                .any(|e| e.name == "folder/inner.txt" && !e.is_dir)
        );

        assert!(provider.exists(&archive_path, Path::new("hello.txt")));
        assert!(provider.exists(&archive_path, Path::new("folder")));
        assert!(provider.exists(&archive_path, Path::new("folder/inner.txt")));
        assert!(!provider.exists(&archive_path, Path::new("nonexistent")));

        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .expect("list root");
        assert_eq!(root.len(), 2);
        assert!(root.iter().any(|e| e.name == "hello.txt" && !e.is_dir));
        assert!(root.iter().any(|e| e.name == "folder" && e.is_dir));

        let sub = provider
            .list_directory(&archive_path, Path::new("folder"))
            .expect("list folder");
        assert_eq!(sub.len(), 1);
        assert!(sub.iter().any(|e| e.name == "inner.txt" && !e.is_dir));
    }

    #[test]
    fn test_supports_compound_extensions() {
        let provider = TarArchiveProvider;

        assert!(provider.supports(Path::new("file.tar.gz")));
        assert!(provider.supports(Path::new("file.tgz")));
        assert!(provider.supports(Path::new("file.tar.bz2")));
        assert!(provider.supports(Path::new("file.tbz2")));
        assert!(provider.supports(Path::new("file.tar.xz")));
        assert!(provider.supports(Path::new("file.txz")));
        assert!(provider.supports(Path::new("file.tar.zst")));
        assert!(provider.supports(Path::new("file.tar.lz4")));
        assert!(provider.supports(Path::new("file.tlz4")));

        // Case-insensitive
        assert!(provider.supports(Path::new("file.TAR.GZ")));
        assert!(provider.supports(Path::new("file.TGZ")));
        assert!(provider.supports(Path::new("file.TAR.BZ2")));

        // Non-matching
        assert!(!provider.supports(Path::new("file.zip")));
        assert!(!provider.supports(Path::new("file.gz"))); // 単純な.gzはtar系ではない
        assert!(provider.supports(Path::new("file.tar")));
        assert!(!provider.supports(Path::new("file.txt")));
    }

    #[test]
    fn test_list_directory_last_modified() {
        use std::time::{Duration, UNIX_EPOCH};
        let temp_dir = tempfile::tempdir().unwrap();
        let expected_mtime = UNIX_EPOCH + Duration::from_secs(TEST_MTIME);

        // tar.gz
        let archive_path = temp_dir.path().join("test.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar());
        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        let file_entry = root.iter().find(|e| e.name == "hello.txt").unwrap();
        assert_eq!(
            file_entry.last_modified,
            Some(expected_mtime),
            "tar.gz file last_modified"
        );
        let sub = provider
            .list_directory(&archive_path, Path::new("folder"))
            .unwrap();
        let inner = sub.iter().find(|e| e.name == "inner.txt").unwrap();
        assert_eq!(
            inner.last_modified,
            Some(expected_mtime),
            "tar.gz subdir file last_modified"
        );

        // tar.bz2
        let archive_path = temp_dir.path().join("test.tar.bz2");
        create_tar_bz2(&archive_path, &make_raw_tar());
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        let file_entry = root.iter().find(|e| e.name == "hello.txt").unwrap();
        assert_eq!(
            file_entry.last_modified,
            Some(expected_mtime),
            "tar.bz2 file last_modified"
        );

        // tar.xz
        let archive_path = temp_dir.path().join("test.tar.xz");
        create_tar_xz(&archive_path, &make_raw_tar());
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        let file_entry = root.iter().find(|e| e.name == "hello.txt").unwrap();
        assert_eq!(
            file_entry.last_modified,
            Some(expected_mtime),
            "tar.xz file last_modified"
        );

        // tar.zst
        let archive_path = temp_dir.path().join("test.tar.zst");
        create_tar_zst(&archive_path, &make_raw_tar());
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        let file_entry = root.iter().find(|e| e.name == "hello.txt").unwrap();
        assert_eq!(
            file_entry.last_modified,
            Some(expected_mtime),
            "tar.zst file last_modified"
        );
    }

    #[test]
    fn test_list_directory_implicit_dir_last_modified_is_none() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("implicit.tar.gz");
        create_tar_gz(&archive_path, &make_raw_tar_implicit_dirs());

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        // 暗黙ディレクトリはヘッダーを持たないため last_modified は None
        let dir_entry = root.iter().find(|e| e.name == "a" && e.is_dir).unwrap();
        assert_eq!(dir_entry.last_modified, None);
    }

    #[test]
    fn test_explicit_dir_after_file_gets_mtime() {
        use std::time::{Duration, UNIX_EPOCH};

        // file が dir エントリより先に来る tar を手動で構築
        let mut builder = tar::Builder::new(Vec::new());

        // 1. folder/inner.txt を先に追加
        let inner_data = b"Inner";
        let mut inner_header = tar::Header::new_gnu();
        inner_header.set_size(inner_data.len() as u64);
        inner_header.set_mode(0o644);
        inner_header.set_mtime(TEST_MTIME);
        inner_header.set_cksum();
        builder
            .append_data(&mut inner_header, "folder/inner.txt", &inner_data[..])
            .unwrap();

        // 2. 明示的な folder/ エントリを後から追加
        let mut dir_header = tar::Header::new_gnu();
        dir_header.set_entry_type(tar::EntryType::Directory);
        dir_header.set_size(0);
        dir_header.set_mode(0o755);
        dir_header.set_mtime(TEST_MTIME);
        dir_header.set_cksum();
        builder
            .append_data(&mut dir_header, "folder/", std::io::empty())
            .unwrap();

        let raw_tar = builder.into_inner().unwrap();
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("test.tar.gz");
        create_tar_gz(&archive_path, &raw_tar);

        let provider = TarArchiveProvider;
        let root = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        let dir_entry = root
            .iter()
            .find(|e| e.name == "folder" && e.is_dir)
            .unwrap();
        assert_eq!(
            dir_entry.last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(TEST_MTIME)),
            "明示的ディレクトリエントリの日時が後から補完されるべき"
        );
    }
}
