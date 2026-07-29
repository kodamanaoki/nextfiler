use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use std::io::{Read as _, Seek, SeekFrom};
use std::path::Path;

/// 単体 .xz ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct XzArchiveProvider;

/// XZ ファイル全ストリームの展開後合計サイズを返す。
/// XZ は複数 stream の連結が有効な形式のため、末尾から全 stream を逆走査して合算する。
/// 解析できない場合は 0 を返す。
fn decompressed_size(archive_path: &Path) -> u64 {
    decompressed_size_inner(archive_path).unwrap_or(0)
}

fn decompressed_size_inner(archive_path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(archive_path).ok()?;
    let file_size = file.seek(SeekFrom::End(0)).ok()?;

    let mut total = 0u64;
    let mut pos = file_size;

    while pos >= 12 {
        // Stream Padding（\x00 の 0-3 バイト）をスキップする
        while pos > 0 {
            file.seek(SeekFrom::Start(pos - 1)).ok()?;
            let mut b = [0u8; 1];
            file.read_exact(&mut b).ok()?;
            if b[0] != 0x00 {
                break;
            }
            pos -= 1;
        }

        if pos < 12 {
            break;
        }

        // XZ ストリームフッター（12 バイト）
        // 形式: CRC32(4) + BackwardSize(4) + StreamFlags(2) + Magic "YZ"(2)
        file.seek(SeekFrom::Start(pos - 12)).ok()?;
        let mut footer = [0u8; 12];
        file.read_exact(&mut footer).ok()?;
        if footer[10] != 0x59 || footer[11] != 0x5A {
            break; // Magic bytes 不一致: XZ stream でない
        }

        // BackwardSize: 格納値は (actual / 4) - 1 なので逆算する
        let stored = u32::from_le_bytes([footer[4], footer[5], footer[6], footer[7]]);
        let backward_size = (stored as u64 + 1) * 4;
        if backward_size + 12 > pos {
            break;
        }

        // インデックス先頭へシーク
        let index_start = pos - 12 - backward_size;
        file.seek(SeekFrom::Start(index_start)).ok()?;

        // Index Indicator: 0x00
        let mut indicator = [0u8; 1];
        file.read_exact(&mut indicator).ok()?;
        if indicator[0] != 0x00 {
            break;
        }

        // Number of Records (VLI)
        let num_records = read_vli(&mut file)?;

        // 各レコードから Unpadded Size と Uncompressed Size を読む
        let mut block_padded_total = 0u64;
        let mut stream_uncompressed = 0u64;
        for _ in 0..num_records {
            let unpadded_size = read_vli(&mut file)?;
            let uncompressed_size = read_vli(&mut file)?;
            // ブロックは 4 バイト境界にパディングされる
            block_padded_total += (unpadded_size + 3) & !3;
            stream_uncompressed += uncompressed_size;
        }
        total += stream_uncompressed;

        // ストリーム全体のサイズ = Stream Header(12) + Blocks + Index + Stream Footer(12)
        let stream_size = 12 + block_padded_total + backward_size + 12;
        if stream_size > pos {
            break;
        }
        pos -= stream_size;
    }

    Some(total)
}

/// XZ VLI（Variable-Length Integer）を読み取る。
/// 各バイトの bit7 が 1 なら続きあり、0 なら最終バイト（LEB128 方式）。
fn read_vli(reader: &mut impl std::io::Read) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let mut buf = [0u8; 1];
        reader.read_exact(&mut buf).ok()?;
        let b = buf[0];
        result |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift >= 63 {
            return None;
        }
    }
}

/// `.xz` 拡張子を除いた内部ファイル名を返す。
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".xz") {
        file_name[..file_name.len() - 3].to_string()
    } else {
        file_name.to_string()
    }
}

impl ArchiveProvider for XzArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["xz"]
    }

    // .tar.xz は TarArchiveProvider が担当するため除外する
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        lower.ends_with(".xz") && !lower.ends_with(".tar.xz")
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
    // new_multi_decoder: 連結 XZ ストリームも正しく展開する
    let decoder = xz2::read::XzDecoder::new_multi_decoder(file);
    read_prefix(decoder, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn create_xz(path: &Path, content: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = xz2::write::XzEncoder::new(file, 6);
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// 2 つの XZ ストリームを連結したファイルを作成する。
    fn create_xz_concatenated(path: &Path, content1: &[u8], content2: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut enc = xz2::write::XzEncoder::new(file, 6);
        enc.write_all(content1).unwrap();
        let file = enc.finish().unwrap();
        let mut enc2 = xz2::write::XzEncoder::new(file, 6);
        enc2.write_all(content2).unwrap();
        enc2.finish().unwrap();
    }

    /// 上限を超えるストリームは先頭 `limit` バイトだけ復号する（#1091）。
    #[test]
    fn bounded_read_returns_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.txt.xz");
        let content: Vec<u8> = std::iter::repeat_n(b'x', 8192).collect();
        create_xz(&path, &content);

        let provider = XzArchiveProvider;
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
    fn test_xz_inner_name() {
        assert_eq!(inner_name(Path::new("data.txt.xz")), "data.txt");
        assert_eq!(inner_name(Path::new("archive.xz")), "archive");
        assert_eq!(inner_name(Path::new("DATA.TXT.XZ")), "DATA.TXT");
    }

    #[test]
    fn test_supports() {
        let provider = XzArchiveProvider;
        assert!(provider.supports(Path::new("file.xz")));
        assert!(provider.supports(Path::new("file.XZ")));
        assert!(!provider.supports(Path::new("file.tar.xz"))); // tar.xz は TarArchiveProvider 担当
        assert!(!provider.supports(Path::new("file.gz")));
    }

    #[test]
    fn test_xz_list_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz(&archive_path, b"Hello World");

        let provider = XzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].size, 11); // "Hello World" の展開後サイズ
        assert!(entries[0].compressed_size > 0);
        assert!(entries[0].last_modified.is_some());
    }

    #[test]
    fn test_xz_decompressed_size_concatenated() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz_concatenated(&archive_path, b"Hello", b" World");

        // 連結ストリームの全展開後サイズを正しく合算できることを確認
        assert_eq!(decompressed_size(&archive_path), 11);
    }

    #[test]
    fn test_xz_list_directory_root() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz(&archive_path, b"Hello World");

        let provider = XzArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
    }

    #[test]
    fn test_xz_list_directory_subdir_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz(&archive_path, b"Hello World");

        let provider = XzArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new("some/dir"))
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_xz_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz(&archive_path, b"Hello World");

        let provider = XzArchiveProvider;
        assert!(provider.exists(&archive_path, Path::new("")));
        assert!(provider.exists(&archive_path, Path::new("data.txt")));
        assert!(!provider.exists(&archive_path, Path::new("other.txt")));
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_xz_read_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz(&archive_path, b"Hello World");

        let provider = XzArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"))
            .unwrap();
        assert_eq!(content, b"Hello World");
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_xz_read_entry_concatenated() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.xz");
        create_xz_concatenated(&archive_path, b"Hello", b" World");

        let provider = XzArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"))
            .unwrap();
        assert_eq!(content, b"Hello World");
    }
}
