use crate::domain::FileSystem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 圧縮アーカイブ内のエントリ情報
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    /// エントリ名（ファイル名またはディレクトリ名）
    pub name: String,
    /// アーカイブ内のフルパス（相対パス）
    pub path: String,
    /// ディレクトリかどうか
    pub is_dir: bool,
    /// 圧縮前サイズ
    pub size: u64,
    /// 圧縮後サイズ
    pub compressed_size: u64,
    /// 最終更新日時
    pub last_modified: Option<std::time::SystemTime>,
}

/// 圧縮形式プロバイダーのトレイト
/// 各圧縮形式（ZIP, 7z, RAR等）はこのトレイトを実装する
pub trait ArchiveProvider: Send + Sync {
    /// 対応する拡張子のリストを返す
    fn supported_extensions(&self) -> &[&str];

    /// 指定した拡張子をサポートしているか
    fn supports(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                self.supported_extensions()
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(e))
            })
            .unwrap_or(false)
    }

    /// アーカイブ内の全エントリを列挙
    fn list_entries(
        &self,
        archive_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>>;

    /// 指定パス配下のエントリを列挙（ディレクトリ内容取得）
    /// internal_path: アーカイブ内の相対パス（ルートの場合は空文字列）
    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
    ) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>>;

    /// エントリが存在するか確認
    fn exists(&self, archive_path: &Path, entry_path: &Path) -> bool;

    /// エントリの内容を読み取る（将来の閲覧機能用）
    #[allow(dead_code)]
    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>>;
}

/// ArchiveFileSystemを生成するファクトリ
pub trait ArchiveFileSystemFactory: Send + Sync {
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
    ) -> Arc<dyn FileSystem>;
    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestProvider;
    impl ArchiveProvider for TestProvider {
        fn supported_extensions(&self) -> &[&str] {
            &["zip", "7z"]
        }
        fn list_entries(&self, _: &Path) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
            unimplemented!()
        }
        fn list_directory(
            &self,
            _: &Path,
            _: &Path,
        ) -> Result<Vec<ArchiveEntry>, Box<dyn std::error::Error>> {
            unimplemented!()
        }
        fn exists(&self, _: &Path, _: &Path) -> bool {
            unimplemented!()
        }
        fn read_entry(&self, _: &Path, _: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
            unimplemented!()
        }
    }

    #[test]
    fn test_supports_matching_extension() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.zip")));
        assert!(provider.supports(Path::new("archive.7z")));
    }

    #[test]
    fn test_supports_case_insensitive() {
        let provider = TestProvider;
        assert!(provider.supports(Path::new("test.ZIP")));
        assert!(provider.supports(Path::new("archive.7Z")));
        assert!(provider.supports(Path::new("Mixed.ZiP")));
    }

    #[test]
    fn test_supports_non_matching_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test.txt")));
        assert!(!provider.supports(Path::new("image.png")));
        assert!(!provider.supports(Path::new("archive.rar"))); // Not in supported list
    }

    #[test]
    fn test_supports_no_extension() {
        let provider = TestProvider;
        assert!(!provider.supports(Path::new("test")));
        assert!(!provider.supports(Path::new("/path/to/file")));
    }
}
