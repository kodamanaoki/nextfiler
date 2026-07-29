use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use std::io::Read;
use std::path::Path;

/// 単体 .zst ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct ZstArchiveProvider;

/// zstd フレームヘッダーからオリジナルの展開後サイズを読み取る。
/// サイズが埋め込まれていない場合は 0 を返す。
fn decompressed_size(archive_path: &Path) -> u64 {
    let Ok(mut file) = std::fs::File::open(archive_path) else {
        return 0;
    };
    // zstd フレームヘッダーの最大サイズ: magic(4) + descriptor(1) + window(1) + dict_id(4) + content_size(8) = 18 bytes
    let mut header = [0u8; 18];
    let n = file.read(&mut header).unwrap_or(0);
    // Ok(Some(n)) = サイズあり / Ok(None) = ヘッダーに未記録 / Err = 不正フレーム
    match zstd::zstd_safe::get_frame_content_size(&header[..n]) {
        Ok(Some(n)) => n,
        _ => 0,
    }
}

/// `.zst` 拡張子を除いた内部ファイル名を返す。
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".zst") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

impl ArchiveProvider for ZstArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["zst"]
    }

    // .tar.zst は TarArchiveProvider が担当するため除外する
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        lower.ends_with(".zst") && !lower.ends_with(".tar.zst")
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
    let decoder = zstd::Decoder::new(file).map_err(AppError::Io)?;
    read_prefix(decoder, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn create_zst(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = zstd::Encoder::new(file, 0).unwrap();
        // コンテンツサイズをフレームヘッダーに書き込む（zstd コマンドと同挙動）
        enc.set_pledged_src_size(Some(content.len() as u64))
            .unwrap();
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// 上限を超えるストリームは先頭 `limit` バイトだけ復号する（#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.zst");
        let content: Vec<u8> = std::iter::repeat_n(b'x', 8192).collect();
        create_zst(&path, &content);

        let provider = ZstArchiveProvider;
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
    fn test_zst_inner_name() {
        assert_eq!(inner_name(Path::new("data.txt.zst")), "data.txt");
        assert_eq!(inner_name(Path::new("archive.zst")), "archive");
        assert_eq!(inner_name(Path::new("DATA.TXT.ZST")), "DATA.TXT");
    }

    #[test]
    fn test_supports() {
        let provider = ZstArchiveProvider;
        assert!(provider.supports(Path::new("file.zst")));
        assert!(provider.supports(Path::new("file.ZST")));
        assert!(!provider.supports(Path::new("file.tar.zst"))); // tar.zst は TarArchiveProvider 担当
        assert!(!provider.supports(Path::new("file.gz")));
    }

    #[test]
    fn test_zst_list_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.zst");
        create_zst(&archive_path, b"Hello World");

        let provider = ZstArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].size, 11); // "Hello World" の展開後サイズ
        assert!(entries[0].compressed_size > 0);
        assert!(entries[0].last_modified.is_some());
    }

    #[test]
    fn test_zst_list_directory_root() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.zst");
        create_zst(&archive_path, b"Hello World");

        let provider = ZstArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
    }

    #[test]
    fn test_zst_list_directory_subdir_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.zst");
        create_zst(&archive_path, b"Hello World");

        let provider = ZstArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new("some/dir"))
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_zst_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.zst");
        create_zst(&archive_path, b"Hello World");

        let provider = ZstArchiveProvider;
        assert!(provider.exists(&archive_path, Path::new("")));
        assert!(provider.exists(&archive_path, Path::new("data.txt")));
        assert!(!provider.exists(&archive_path, Path::new("other.txt")));
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_zst_read_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.zst");
        create_zst(&archive_path, b"Hello World");

        let provider = ZstArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"))
            .unwrap();
        assert_eq!(content, b"Hello World");
    }
}
