use crate::domain::archive_provider::{
    ArchiveFileSystemFactory, ArchiveProvider, is_archive_extension,
};
use crate::domain::error::AppError;
use crate::domain::file_system::ListingSink;
use crate::domain::{FileItem, FileSystem, FileType};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// アーカイブファイルを `FileSystem` トレイトとして扱うアダプター。
///
/// `ArchiveProvider` に処理を委譲することで、ZIP / RAR / 7z / tar 系など
/// 複数の圧縮形式をファイルシステムとして統一的にナビゲートできる。
///
/// # 読み取り専用
/// 書き込み操作（`as_writable`）および圧縮操作（`as_compressible`）は常に `None` を返す。
/// アーカイブ内のファイルは展開せずに閲覧専用として扱われる。
///
/// # パス規則
/// アーカイブ内パスは `/` 区切りの相対パスで表現する。
/// ルートは空文字列または `"."` で表す。
pub struct ArchiveFileSystem {
    archive_path: PathBuf,
    provider: Arc<dyn ArchiveProvider>,
    /// ネストしたアーカイブを開くために展開した一時ディレクトリの生存管理ハンドル。
    /// Drop 時に一時ディレクトリごと削除される。物理アーカイブ直開きの場合は空。
    _temp_guards: Vec<tempfile::TempDir>,
}

impl ArchiveFileSystem {
    pub fn new(archive_path: PathBuf, provider: Arc<dyn ArchiveProvider>) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: Vec::new(),
        }
    }

    /// 一時ディレクトリ guard 付きで生成する（ネストしたアーカイブ用）。
    pub fn with_temp_guards(
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
    ) -> Self {
        Self {
            archive_path,
            provider,
            _temp_guards: temp_guards,
        }
    }
}

impl FileSystem for ArchiveFileSystem {
    /// `path` 直下のエントリを列挙する。先頭に `".."` エントリを必ず付加する。
    ///
    /// `path` が空文字列または `"."` の場合はルートとみなし、`".."` の `path` フィールドを
    /// `".."` に設定する。それ以外は `path.parent()` を `".."` のパスとして使用する。
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        let entries = self.provider.list_directory(&self.archive_path, path)?;

        let mut items = Vec::new();

        // 親ディレクトリ ".." の追加
        // ルートかどうかの判定 (空文字列 or .)
        let is_root = path.as_os_str().is_empty() || path == Path::new(".");

        items.push(FileItem::new(
            "..".to_string(),
            if is_root {
                PathBuf::from("..")
            } else {
                path.parent().unwrap_or(Path::new("")).to_path_buf()
            },
            FileType::ParentDir,
            0,
            None,
            0,
        ));

        for entry in entries {
            let file_type = if entry.is_dir {
                FileType::Directory
            } else if is_archive_extension(&entry.name) {
                // アーカイブ内のアーカイブ（ネスト）も、物理FS と同様に進入可能とする。
                FileType::Archive
            } else {
                FileType::File
            };

            items.push(FileItem::new(
                entry.name,
                PathBuf::from(&entry.path),
                file_type,
                entry.size,
                entry.last_modified,
                0,
            ));
        }

        sink.push_batch(items);
        Ok(())
    }

    /// `path` に対応するエントリが存在するか返す。判定は `ArchiveProvider` に委譲する。
    fn exists(&self, path: &Path) -> bool {
        self.provider.exists(&self.archive_path, path)
    }

    /// アーカイブ内にドライブの概念はないため、常に空ベクターを返す。
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(Vec::new())
    }

    /// `path` に対応する `FileItem` を返す。
    ///
    /// `".."` は `ParentDir` として即座に返す。それ以外は**親ディレクトリを列挙して当該名の
    /// エントリを引き**、そのエントリの `is_dir` で `Directory` / `File` を判定する。
    /// `list_directory` は暗黙的ディレクトリも明示的ディレクトリも末尾スラッシュ無しの `path`
    /// で返すため、末尾スラッシュの有無で判定すると暗黙的ディレクトリを File と誤判定する。
    /// 親エントリ参照なら `list_directory` と構造的に一致し、全 provider で齟齬が出ない。
    /// サイズ・更新日時も同じ `ArchiveEntry`（既に列挙済み）から反映するため追加 I/O は無く、
    /// `list_directory` と同一の値を返す。仮想ファイルのドラッグ／クリップボード時に
    /// `FILEDESCRIPTORW` のサイズが埋まる（#1009）。
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // アーカイブ内での ".." は特殊な ParentDir として扱う必要はない（親の物理パスやアーカイブ内フォルダになる）
        // ただし、list_directory で ".." を作っているのと整合性を取る
        if path == Path::new("..") {
            let _is_root = true; // 仮定：親を取得しようとしている
            return Ok(FileItem::new(
                "..".to_string(),
                PathBuf::from(".."),
                FileType::ParentDir,
                0,
                None,
                0,
            ));
        }

        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let parent = path.parent().unwrap_or(Path::new(""));

        // 親ディレクトリを列挙し、名前一致するエントリの is_dir を権威として用いる。
        let entries = self.provider.list_directory(&self.archive_path, parent)?;
        let entry = entries
            .into_iter()
            .find(|e| e.name == name)
            .ok_or_else(|| {
                AppError::ArchiveError(format!("Path not found in archive: {}", path.display()))
            })?;

        let file_type = if entry.is_dir {
            FileType::Directory
        } else if is_archive_extension(&name) {
            FileType::Archive
        } else {
            FileType::File
        };

        Ok(FileItem::new(
            name,
            path.to_path_buf(),
            file_type,
            entry.size,
            entry.last_modified,
            0,
        ))
    }

    /// パスの最終コンポーネントを表示名として返す。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name().map(|n| n.to_string_lossy().to_string())
    }

    /// アーカイブ内エントリの内容をバイト列として読み出し、読み取りストリームを返す。
    ///
    /// ネストしたアーカイブを開く際、ルーターがこの経路で内側アーカイブのバイトを
    /// 取得して一時ファイルへ展開する。`ArchiveProvider::read_entry` に委譲する。
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let bytes = self.provider.read_entry(&self.archive_path, path)?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }
}

/// `ArchiveFileSystemFactory` の本番実装。
///
/// `FileSystemRouter` に登録され、アーカイブを開く際に `ArchiveFileSystem` を生成する。
pub struct ArchiveFileSystemFactoryImpl;

impl ArchiveFileSystemFactory for ArchiveFileSystemFactoryImpl {
    fn create(
        &self,
        archive_path: PathBuf,
        provider: Arc<dyn ArchiveProvider>,
        temp_guards: Vec<tempfile::TempDir>,
    ) -> Arc<dyn FileSystem> {
        Arc::new(ArchiveFileSystem::with_temp_guards(
            archive_path,
            provider,
            temp_guards,
        ))
    }

    fn clone_box(&self) -> Box<dyn ArchiveFileSystemFactory> {
        Box::new(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockArchiveProvider;

    #[test]
    fn test_list_directory_includes_parent_entry() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider returns empty entries, but ArchiveFileSystem adds ".."
        let items = crate::domain::file_system::collect_directory(&fs, Path::new("folder"))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].file_type, FileType::ParentDir);
    }

    #[test]
    fn test_list_directory_at_root() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        let items = crate::domain::file_system::collect_directory(&fs, Path::new(""))
            .expect("Failed to list");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "..");
        assert_eq!(items[0].path, PathBuf::from(".."));
    }

    #[test]
    fn test_exists_delegates_to_provider() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        // MockArchiveProvider::exists always returns true
        assert!(fs.exists(Path::new("any/path")));
    }

    #[test]
    fn test_read_only_operations_return_none() {
        let provider = Arc::new(MockArchiveProvider);
        let fs = ArchiveFileSystem::new(PathBuf::from("test.zip"), provider);

        assert!(fs.as_writable().is_none());
        assert!(fs.as_compressible().is_none());
    }

    /// 明示的ディレクトリエントリ（`folder/`）を持つ ZIP で、`get_item` が
    /// 末尾スラッシュ無しのパスでも Directory / File を正しく判定することを検証する。
    #[test]
    fn test_get_item_directory_distinction() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("explicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.add_directory("folder/", options).unwrap();
        zip.start_file("folder/file.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        // list_directory はディレクトリのパスを末尾スラッシュ無しで返すため、その形でも Directory 判定。
        let item_dir = fs
            .get_item(Path::new("folder"))
            .expect("Failed to get item");
        assert_eq!(item_dir.file_type, FileType::Directory);
        assert_eq!(item_dir.name, "folder");

        let item_file = fs
            .get_item(Path::new("folder/file.txt"))
            .expect("Failed to get item");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "file.txt");
    }

    /// 暗黙的ディレクトリ（`a/b/c.txt` のみで `a/`・`a/b/` エントリ無し）の回帰テスト。
    /// `get_item` が暗黙的ディレクトリを Directory として判定する（Issue #601）。
    #[test]
    fn test_get_item_implicit_directory() {
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::io::Write;
        use zip::write::FileOptions;

        let temp_dir = tempfile::tempdir().unwrap();
        let zip_path = temp_dir.path().join("implicit.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            FileOptions::<()>::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a/b/c.txt", options).unwrap();
        zip.write_all(b"content").unwrap();
        zip.finish().unwrap();

        let fs = ArchiveFileSystem::new(zip_path, Arc::new(ZipArchiveProvider::default()));

        let item_a = fs.get_item(Path::new("a")).expect("Failed to get item 'a'");
        assert_eq!(item_a.file_type, FileType::Directory);
        assert_eq!(item_a.name, "a");

        let item_ab = fs
            .get_item(Path::new("a/b"))
            .expect("Failed to get item 'a/b'");
        assert_eq!(item_ab.file_type, FileType::Directory);
        assert_eq!(item_ab.name, "b");

        let item_file = fs
            .get_item(Path::new("a/b/c.txt"))
            .expect("Failed to get item 'a/b/c.txt'");
        assert_eq!(item_file.file_type, FileType::File);
        assert_eq!(item_file.name, "c.txt");

        // 存在しないパスはエラー。
        assert!(fs.get_item(Path::new("a/nonexistent")).is_err());
    }

    #[test]
    fn test_factory_creates_archive_filesystem() {
        let factory = ArchiveFileSystemFactoryImpl;
        let provider = Arc::new(MockArchiveProvider);
        let fs = factory.create(PathBuf::from("test.zip"), provider, Vec::new());
        assert!(fs.list_drives().is_ok());
    }
}
