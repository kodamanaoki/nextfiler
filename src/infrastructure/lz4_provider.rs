use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use std::path::Path;

/// 単体 .lz4 ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct Lz4ArchiveProvider;

/// `.lz4` 拡張子を除いた内部ファイル名を返す。
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".lz4") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

/// LZ4 フレームヘッダーを直接解析して展開後サイズを返す。
/// FLG バイトの C.Size フラグ（bit3）が立っている場合のみサイズを読み取る。
/// フレームにサイズが埋め込まれていない場合は 0 を返す。
fn decompressed_size(archive_path: &Path) -> u64 {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(archive_path) else {
        return 0;
    };
    // Magic Number (4 bytes)
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return 0;
    }
    if magic != [0x04, 0x22, 0x4D, 0x18] {
        return 0;
    }
    // FLG byte + BD byte
    let mut flg_bd = [0u8; 2];
    if file.read_exact(&mut flg_bd).is_err() {
        return 0;
    }
    // FLG bit3 = C.Size flag（content size present）
    if flg_bd[0] & 0x08 == 0 {
        return 0;
    }
    let mut size_bytes = [0u8; 8];
    if file.read_exact(&mut size_bytes).is_err() {
        return 0;
    }
    u64::from_le_bytes(size_bytes)
}

impl ArchiveProvider for Lz4ArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["lz4"]
    }

    // .tar.lz4 は TarArchiveProvider が担当するため除外する
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        lower.ends_with(".lz4") && !lower.ends_with(".tar.lz4")
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        let name = inner_name(archive_path);
        let size = decompressed_size(archive_path);
        let compressed_size = std::fs::metadata(archive_path)
            .map(|m| m.len())
            .unwrap_or(0);
        let last_modified = std::fs::metadata(archive_path)
            .ok()
            .and_then(|m| m.modified().ok());
        Ok(vec![ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir: false,
            size,
            compressed_size,
            last_modified,
        }])
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let target = internal_path.to_string_lossy();
        if target.is_empty() {
            self.list_entries(archive_path)
        } else {
            Ok(Vec::new())
        }
    }

    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool {
        let path_str = entry_path.to_string_lossy();
        if path_str.is_empty() {
            return true;
        }
        path_str == inner_name(archive_path)
    }

    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
        read_entry_limited(archive_path, entry_path, u64::MAX)
    }

    /// 列挙時のサイズは常に `0`（未知）のため、展開するバイト数そのものを抑える（#1091）。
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
    let expected = inner_name(archive_path);
    let path_str = entry_path.to_string_lossy();
    if path_str != expected {
        return Err(AppError::ArchiveError(format!(
            "Entry not found: {path_str}"
        )));
    }
    let file = std::fs::File::open(archive_path).map_err(AppError::Io)?;
    let decoder = lz4_flex::frame::FrameDecoder::new(file);
    read_prefix(decoder, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn create_lz4(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = lz4_flex::frame::FrameEncoder::new(file);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_lz4_with_content_size(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let frame_info = lz4_flex::frame::FrameInfo::new().content_size(Some(content.len() as u64));
        let mut enc = lz4_flex::frame::FrameEncoder::with_frame_info(frame_info, file);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// 上限を超えるストリームは先頭 `limit` バイトだけ復号する（#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.lz4");
        let content: Vec<u8> = std::iter::repeat_n(b'x', 8192).collect();
        create_lz4(&path, &content);

        let provider = Lz4ArchiveProvider;
        assert_eq!(
            provider
                .read_entry_bounded(&path, Path::new("data.txt"), 64)
                .unwrap(),
            &content[..64]
        );
        assert_eq!(
            provider
                .read_entry_bounded(&path, Path::new("data.txt"), 1 << 20)
                .unwrap(),
            content
        );
    }

    #[test]
    fn test_decompressed_size_with_content_size() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4_with_content_size(&archive_path, b"Hello World");
        assert_eq!(decompressed_size(&archive_path), 11);
    }

    #[test]
    fn test_decompressed_size_without_content_size() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");
        assert_eq!(decompressed_size(&archive_path), 0);
    }

    #[test]
    fn test_lz4_inner_name() {
        assert_eq!(inner_name(Path::new("data.txt.lz4")), "data.txt");
        assert_eq!(inner_name(Path::new("archive.lz4")), "archive");
        assert_eq!(inner_name(Path::new("DATA.TXT.LZ4")), "DATA.TXT");
    }

    #[test]
    fn test_supports() {
        let provider = Lz4ArchiveProvider;
        assert!(provider.supports(Path::new("file.lz4")));
        assert!(provider.supports(Path::new("file.LZ4")));
        assert!(!provider.supports(Path::new("file.tar.lz4"))); // tar.lz4 は TarArchiveProvider 担当
        assert!(!provider.supports(Path::new("file.gz")));
    }

    #[test]
    fn test_lz4_list_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");

        let provider = Lz4ArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
        assert!(!entries[0].is_dir);
        assert!(entries[0].compressed_size > 0);
        assert!(entries[0].last_modified.is_some());
    }

    #[test]
    fn test_lz4_list_directory_root() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");

        let provider = Lz4ArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
    }

    #[test]
    fn test_lz4_list_directory_subdir_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");

        let provider = Lz4ArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new("some/dir"))
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_lz4_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");

        let provider = Lz4ArchiveProvider;
        assert!(provider.exists(&archive_path, Path::new("")));
        assert!(provider.exists(&archive_path, Path::new("data.txt")));
        assert!(!provider.exists(&archive_path, Path::new("other.txt")));
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_lz4_read_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.lz4");
        create_lz4(&archive_path, b"Hello World");

        let provider = Lz4ArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"))
            .unwrap();
        assert_eq!(content, b"Hello World");
    }
}
