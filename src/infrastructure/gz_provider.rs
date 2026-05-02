use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider};
use crate::domain::error::AppError;
#[cfg(feature = "file-viewer")]
use bzip2::read::BzDecoder;
#[cfg(feature = "file-viewer")]
use flate2::read::GzDecoder;
#[cfg(feature = "file-viewer")]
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
        let name = inner_name(archive_path);
        Ok(vec![ArchiveEntry {
            name: name.clone(),
            path: name,
            is_dir: false,
            size: 0,
            compressed_size: 0,
            last_modified: None,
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

    #[cfg(feature = "file-viewer")]
    fn read_entry(&self, archive_path: &Path, entry_path: &Path) -> Result<Vec<u8>, AppError> {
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
        let mut reader: Box<dyn Read> = match ext.as_str() {
            "gz" => Box::new(GzDecoder::new(file)),
            "bz2" => Box::new(BzDecoder::new(file)),
            _ => {
                return Err(AppError::ArchiveError(format!(
                    "Unsupported extension: {ext}"
                )));
            }
        };
        let mut buffer = Vec::new();
        reader.read_to_end(&mut buffer).map_err(AppError::Io)?;
        Ok(buffer)
    }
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

    fn create_bz2(path: &Path, content: &[u8]) {
        use bzip2::Compression;
        use bzip2::write::BzEncoder;
        let file = File::create(path).unwrap();
        let mut enc = BzEncoder::new(file, Compression::default());
        enc.write_all(content).unwrap();
        enc.finish().unwrap();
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
