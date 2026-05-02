use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
use std::collections::HashSet;
#[cfg(feature = "file-viewer")]
use std::io::Read;
use std::path::Path;
use std::time::SystemTime;

#[derive(Default)]
pub struct LzhArchiveProvider;

/// LZH ヘッダーのファイル名バイト列を文字列にデコードする。
/// まず UTF-8 を試み、失敗した場合は CP932 (Shift-JIS) にフォールバックする。
fn decode_filename(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    let (decoded, _, _) = encoding_rs::SHIFT_JIS.decode(raw);
    decoded.into_owned()
}

/// `parse_pathname_to_str()` が出力する `%xx` エスケープを元のバイト列に戻す。
fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                result.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        result.push(bytes[i]);
        i += 1;
    }
    result
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// ヘッダーからアーカイブ内パスを取得し、CP932 を考慮してデコードする。
/// `parse_pathname_to_str()` はすべてのヘッダーレベルで正しいパスを返し、
/// 非ASCII を `%xx` にエスケープするため、ここでそれを元に戻して再デコードする。
fn decode_lzh_path(header: &delharc::LhaHeader) -> String {
    let escaped = header.parse_pathname_to_str();
    let raw = percent_decode(&escaped);
    decode_filename(&raw)
}

/// アーカイブ内パスを正規化する（バックスラッシュをスラッシュに変換し末尾スラッシュを除去）。
fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

/// `TimestampResult` を `Option<SystemTime>` に変換する。
fn ts_to_system_time(ts: delharc::TimestampResult) -> Option<SystemTime> {
    ts.to_utc().map(SystemTime::from)
}

/// LZH アーカイブの全エントリを列挙して返す。
fn read_all_entries(archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
    let mut reader =
        delharc::parse_file(archive_path).map_err(AppError::Io)?;

    let mut entries = Vec::new();

    loop {
        let path_str = normalize_path(&decode_lzh_path(reader.header()));

        if !path_str.is_empty() {
            let is_dir = reader.header().is_directory();
            let size = reader.header().original_size;
            let compressed_size = reader.header().compressed_size;
            let last_modified = ts_to_system_time(reader.header().parse_last_modified());

            entries.push(ArchiveEntry {
                name: path_str.clone(),
                path: path_str,
                is_dir,
                size,
                compressed_size,
                last_modified,
            });
        }

        if !reader.next_file().map_err(|e| AppError::ArchiveError(e.to_string()))? {
            break;
        }
    }

    Ok(entries)
}

impl ArchiveProvider for LzhArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lzh", "lha"]
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        read_all_entries(archive_path)
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target_dir =
            normalize_path(&internal_path.to_string_lossy().replace('\\', "/"));
        let target_prefix = if target_dir.is_empty() {
            String::new()
        } else {
            format!("{}/", target_dir)
        };

        let all_entries = read_all_entries(archive_path)?;
        let mut seen = HashSet::new();
        let mut entries: Vec<ArchiveEntry> = all_entries
            .into_iter()
            .filter_map(|entry| {
                let full = &entry.path;
                if !target_prefix.is_empty() && !full.starts_with(&target_prefix) {
                    return None;
                }

                let relative = &full[target_prefix.len()..];
                if relative.is_empty() {
                    return None;
                }

                if let Some(slash_pos) = relative.find('/') {
                    let dir_name = &relative[..slash_pos];
                    if dir_name.is_empty() {
                        return None;
                    }
                    Some(ArchiveEntry {
                        name: dir_name.to_string(),
                        path: format!("{}{}", target_prefix, dir_name),
                        is_dir: true,
                        size: 0,
                        compressed_size: 0,
                        last_modified: None,
                    })
                } else {
                    Some(ArchiveEntry {
                        name: relative.to_string(),
                        path: full.clone(),
                        is_dir: entry.is_dir,
                        size: entry.size,
                        compressed_size: entry.compressed_size,
                        last_modified: entry.last_modified,
                    })
                }
            })
            .filter(|e| seen.insert(e.name.clone()))
            .collect();

        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return b.is_dir.cmp(&a.is_dir);
            }
            a.name.cmp(&b.name)
        });

        Ok(entries)
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str =
            normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));
        if path_str.is_empty() {
            return true;
        }

        let Ok(entries) = read_all_entries(archive_path) else {
            return false;
        };

        if entries.iter().any(|e| e.path == path_str) {
            return true;
        }

        let dir_prefix = format!("{}/", path_str);
        entries.iter().any(|e| e.path.starts_with(&dir_prefix))
    }

    #[cfg(feature = "file-viewer")]
    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        let target =
            normalize_path(&entry_path.to_string_lossy().replace('\\', "/"));

        let mut reader = delharc::parse_file(archive_path).map_err(AppError::Io)?;

        loop {
            let path_str = normalize_path(&decode_lzh_path(reader.header()));

            if path_str == target {
                let mut buf = Vec::new();
                reader.read_to_end(&mut buf).map_err(AppError::Io)?;
                return Ok(buf);
            }

            if !reader.next_file().map_err(|e| AppError::ArchiveError(e.to_string()))? {
                break;
            }
        }

        Err(AppError::ArchiveError(format!(
            "Entry not found: {target}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests/fixtures/test.lzh");
        path
    }

    #[test]
    fn test_supports() {
        let provider = LzhArchiveProvider;
        assert!(provider.supports(Path::new("archive.lzh")));
        assert!(provider.supports(Path::new("archive.lha")));
        assert!(provider.supports(Path::new("ARCHIVE.LZH")));
        assert!(!provider.supports(Path::new("file.zip")));
    }

    #[test]
    fn test_lzh_list_entries() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let entries = provider.list_entries(&path).unwrap();
        assert!(!entries.is_empty(), "LZH should have at least one entry");
        let has_hello = entries
            .iter()
            .any(|e| e.name.to_lowercase().ends_with("hello.txt"));
        assert!(
            has_hello,
            "Should contain hello.txt, entries: {:?}",
            entries.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_lzh_list_directory_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let entries = provider.list_directory(&path, Path::new("")).unwrap();
        assert!(!entries.is_empty());
    }

    #[test]
    fn test_lzh_list_directory_subdir() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let root = provider.list_directory(&path, Path::new("")).unwrap();
        if let Some(dir) = root.iter().find(|e| e.is_dir) {
            let sub = provider
                .list_directory(&path, Path::new(&dir.path))
                .unwrap();
            assert!(!sub.is_empty());
        }
    }

    #[test]
    fn test_lzh_exists_root() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        assert!(provider.exists(&path, Path::new("")));
    }

    #[test]
    fn test_lzh_exists_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let entries = provider.list_entries(&path).unwrap();
        if let Some(entry) = entries.first() {
            assert!(provider.exists(&path, Path::new(&entry.path)));
        }
        assert!(!provider.exists(&path, Path::new("NONEXISTENT_XYZ.TXT")));
    }

    #[test]
    fn test_lzh_implicit_directories() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let entries = provider.list_entries(&path).unwrap();
        if entries.iter().any(|e| e.path.contains('/')) {
            let root = provider.list_directory(&path, Path::new("")).unwrap();
            let dirs: Vec<_> = root.iter().filter(|e| e.is_dir).collect();
            assert!(!dirs.is_empty(), "Should have at least one directory entry");
        }
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_lzh_read_entry() {
        let path = fixture_path();
        let provider = LzhArchiveProvider;
        let entries = provider.list_entries(&path).unwrap();
        if let Some(file_entry) = entries.iter().find(|e| !e.is_dir) {
            let content = provider
                .read_entry(&path, Path::new(&file_entry.path))
                .unwrap();
            assert!(!content.is_empty());
        }
    }
}
