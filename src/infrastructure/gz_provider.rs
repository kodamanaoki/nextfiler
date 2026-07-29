use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use std::io::Read;
use std::path::Path;

/// 単体 .gz / .bz2 ファイル用プロバイダー。
/// アーカイブとして開くと、圧縮前のファイル（拡張子を除いた名前）1エントリを返す。
#[derive(Default)]
pub struct GzArchiveProvider;

/// `.gz` / `.bz2` 拡張子を除いた内部ファイル名を返す。
fn inner_name(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let lower = file_name.to_lowercase();
    if lower.ends_with(".gz") {
        file_name[..file_name.len() - 3].to_string()
    } else if lower.ends_with(".bz2") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

impl ArchiveProvider for GzArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["gz", "bz2"]
    }

    // .tar.gz / .tar.bz2 は TarArchiveProvider が担当するため除外する
    fn supports(&self, path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = file_name.to_lowercase();
        (lower.ends_with(".gz") && !lower.ends_with(".tar.gz"))
            || (lower.ends_with(".bz2") && !lower.ends_with(".tar.bz2"))
    }

    fn list_entries(&self, archive_path: &Path) -> Result<Vec<ArchiveEntry>, AppError> {
        use std::io::{Read, Seek, SeekFrom};

        let name = inner_name(archive_path);
        let ext = archive_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let (size, last_modified) = match ext.as_str() {
            "gz" => {
                let mut file = std::fs::File::open(archive_path).map_err(AppError::Io)?;
                // gzip ヘッダー: bytes 4-7 = MTIME (little-endian u32, Unix timestamp)
                let mut buf = [0u8; 8];
                file.read_exact(&mut buf).map_err(AppError::Io)?;
                let mtime = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
                // gzip トレーラー末尾 4 バイト = ISIZE (元ファイルサイズ mod 2^32)
                file.seek(SeekFrom::End(-4)).map_err(AppError::Io)?;
                let mut isize_buf = [0u8; 4];
                file.read_exact(&mut isize_buf).map_err(AppError::Io)?;
                let size = u32::from_le_bytes(isize_buf) as u64;
                let last_modified = if mtime != 0 {
                    use std::time::{Duration, UNIX_EPOCH};
                    UNIX_EPOCH.checked_add(Duration::from_secs(mtime as u64))
                } else {
                    None
                };
                (size, last_modified)
            }
            _ => {
                // bz2 はフォーマット上サイズ情報を持たないため size=0、
                // last_modified は xz/zst/lz4 と同様に fs メタデータから取得
                let last_modified = std::fs::metadata(archive_path)
                    .ok()
                    .and_then(|m| m.modified().ok());
                (0u64, last_modified)
            }
        };

        Ok(vec![ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir: false,
            size,
            compressed_size: 0,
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

    /// 列挙時のサイズは当てにならない（`.bz2` は `0`、`.gz` の ISIZE は 2^32 の剰余）ため、
    /// 展開するバイト数そのものを `limit` で抑える（#1091）。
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
    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let reader: Box<dyn Read> = match ext.as_str() {
        "gz" => Box::new(GzDecoder::new(file)),
        "bz2" => Box::new(BzDecoder::new(file)),
        _ => {
            return Err(AppError::ArchiveError(format!(
                "Unsupported extension: {ext}"
            )));
        }
    };
    read_prefix(reader, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::fs::File;
    use std::io::Write;

    fn create_gz(path: &Path, content: &[u8]) {
        let file = File::create(path).unwrap();
        let mut enc = GzEncoder::new(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_gz_with_mtime(path: &Path, content: &[u8], mtime: u32) {
        use flate2::GzBuilder;
        let file = File::create(path).unwrap();
        let mut enc = GzBuilder::new()
            .mtime(mtime)
            .write(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    fn create_bz2(path: &Path, content: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
    }

    /// `read_entry_bounded()` がストリームの末尾まで復号していないことを、**読み取りの境界**で
    /// 検証する（#1091）。
    ///
    /// gzip の末尾を削った（CRC32 + ISIZE を欠いた）ファイルを作る。最後まで読む実装は
    /// トレーラーに達して失敗するので、先頭だけ取る実装との違いがバイト数ではなく成否として
    /// 現れる。単体圧縮は列挙サイズが当てにならないため、この経路の防御は上限のみが頼り。
    #[test]
    fn bounded_read_stops_before_the_end_of_the_stream() {
        let dir = tempfile::tempdir().unwrap();
        let gz_path = dir.path().join("data.txt.gz");
        let content: Vec<u8> = std::iter::repeat_n(b'q', 64 * 1024).collect();
        create_gz(&gz_path, &content);

        // gzip トレーラー（CRC32 + ISIZE の 8 バイト）を落として「最後まで読めない」状態にする。
        let raw = std::fs::read(&gz_path).unwrap();
        std::fs::write(&gz_path, &raw[..raw.len() - 8]).unwrap();

        let provider = GzArchiveProvider;
        assert!(
            provider
                .read_entry(&gz_path, Path::new("data.txt"))
                .is_err(),
            "末尾まで復号する実装は失敗するはず（テストの前提の確認）"
        );

        let prefix = provider
            .read_entry_bounded(&gz_path, Path::new("data.txt"), 32)
            .expect("上限まで復号するだけなら末尾に達しないので成功するはず");
        assert_eq!(prefix, &content[..32]);
    }

    #[test]
    fn test_gz_inner_name() {
        assert_eq!(inner_name(Path::new("data.txt.gz")), "data.txt");
        assert_eq!(inner_name(Path::new("archive.gz")), "archive");
        assert_eq!(inner_name(Path::new("DATA.TXT.GZ")), "DATA.TXT");
        assert_eq!(inner_name(Path::new("file.txt.bz2")), "file.txt");
        assert_eq!(inner_name(Path::new("archive.bz2")), "archive");
    }

    #[test]
    fn test_supports() {
        let provider = GzArchiveProvider;
        assert!(provider.supports(Path::new("file.gz")));
        assert!(provider.supports(Path::new("file.GZ")));
        assert!(provider.supports(Path::new("file.bz2")));
        assert!(provider.supports(Path::new("file.BZ2")));
        assert!(!provider.supports(Path::new("file.tar.gz"))); // tar.gz は TarArchiveProvider 担当
        assert!(!provider.supports(Path::new("file.zip")));
    }

    #[test]
    fn test_gz_list_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        create_gz(&archive_path, b"Hello World");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
        assert!(!entries[0].is_dir);
    }

    #[test]
    fn test_gz_list_directory_root() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        create_gz(&archive_path, b"Hello World");

        let provider = GzArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new(""))
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "data.txt");
    }

    #[test]
    fn test_gz_list_directory_subdir_empty() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        create_gz(&archive_path, b"Hello World");

        let provider = GzArchiveProvider;
        let entries = provider
            .list_directory(&archive_path, Path::new("some/dir"))
            .unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_gz_exists() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        create_gz(&archive_path, b"Hello World");

        let provider = GzArchiveProvider;
        assert!(provider.exists(&archive_path, Path::new("")));
        assert!(provider.exists(&archive_path, Path::new("data.txt")));
        assert!(!provider.exists(&archive_path, Path::new("other.txt")));
    }

    #[test]
    fn test_bz2_list_entries() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("file.txt.bz2");
        create_bz2(&archive_path, b"BZ2 Content");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "file.txt");
    }

    #[test]
    fn test_gz_size_and_mtime() {
        use std::time::{Duration, UNIX_EPOCH};
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        let content = b"Hello World";
        let mtime: u32 = 1_700_000_000;
        create_gz_with_mtime(&archive_path, content, mtime);

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries[0].size, content.len() as u64);
        assert_eq!(
            entries[0].last_modified,
            Some(UNIX_EPOCH + Duration::from_secs(mtime as u64))
        );
    }

    #[test]
    fn test_gz_mtime_zero_gives_none() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        // GzEncoder::new はデフォルトで mtime=0
        create_gz(&archive_path, b"data");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        assert_eq!(entries[0].last_modified, None);
    }

    #[test]
    fn test_bz2_last_modified_from_fs() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("file.txt.bz2");
        create_bz2(&archive_path, b"BZ2 Content");

        let provider = GzArchiveProvider;
        let entries = provider.list_entries(&archive_path).unwrap();
        // bz2 はフォーマット上サイズ情報なし
        assert_eq!(entries[0].size, 0);
        // last_modified は fs メタデータから取得
        assert!(entries[0].last_modified.is_some());
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_gz_read_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("data.txt.gz");
        create_gz(&archive_path, b"Hello World");

        let provider = GzArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("data.txt"))
            .unwrap();
        assert_eq!(content, b"Hello World");
    }

    #[cfg(feature = "file-viewer")]
    #[test]
    fn test_bz2_read_entry() {
        let temp_dir = tempfile::tempdir().unwrap();
        let archive_path = temp_dir.path().join("file.txt.bz2");
        create_bz2(&archive_path, b"BZ2 Content");

        let provider = GzArchiveProvider;
        let content = provider
            .read_entry(&archive_path, Path::new("file.txt"))
            .unwrap();
        assert_eq!(content, b"BZ2 Content");
    }
}
