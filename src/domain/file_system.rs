use super::error::AppError;
use super::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Copy)]
pub enum FileType {
    File,
    Directory,
    Symlink,
    Archive,
    ParentDir,
    ShellNamespace,
    Unknown,
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        matches!(self, FileType::Directory | FileType::ParentDir)
    }
}

#[derive(Debug, Clone)]
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub name: String,
    pub path: PathBuf,
    pub file_type: FileType,
    pub size: u64,
    pub last_modified: Option<SystemTime>,
    pub attributes: u32,
}

impl FileItem {
    pub fn new(
        name: String,
        path: PathBuf,
        file_type: FileType,
        size: u64,
        last_modified: Option<SystemTime>,
        attributes: u32,
    ) -> Self {
        Self {
            name,
            path,
            file_type,
            size,
            last_modified,
            attributes,
        }
    }

    pub fn is_dir(&self) -> bool {
        self.file_type == FileType::Directory
    }
}

/// 列挙された項目のバッチ受け取り先。
///
/// `list_directory` は走査を進めながら、得られた項目を 1 回以上の
/// `push_batch` 呼び出しに分けて渡す。実装は呼ばれるたびに追記する。
/// 全件を 1 つの `Vec` で受け取りたい呼び出し側は [`collect_directory`] を使う。
pub trait ListingSink {
    fn push_batch(&mut self, items: Vec<FileItem>);
}

/// 受け取った項目をすべて 1 つの `Vec` に蓄積する [`ListingSink`]。
/// [`collect_directory`] の内部実装に使う。
#[derive(Default)]
pub struct VecSink {
    pub items: Vec<FileItem>,
}

impl ListingSink for VecSink {
    fn push_batch(&mut self, items: Vec<FileItem>) {
        self.items.extend(items);
    }
}

/// `list_directory` をストリーミングではなく従来どおり全件 `Vec` で受け取るヘルパー。
/// 内部で [`VecSink`] を使い、キャンセルトークンは渡さない。
pub fn collect_directory(fs: &dyn FileSystem, path: &Path) -> Result<Vec<FileItem>, AppError> {
    let mut sink = VecSink::default();
    fs.list_directory(path, &mut sink, None)?;
    Ok(sink.items)
}

/// Returns true if `a` and `b` are the **same filesystem instance**.
///
/// Uses pointer (instance) identity only. Two independently-constructed
/// instances of the same concrete type (e.g. a personal and a work OneDrive
/// account) are intentionally treated as *different* filesystems, so that
/// cross-account copies fall back to streaming via `cross_fs_copy_items`
/// instead of attempting a server-side copy across accounts.
pub fn is_same_filesystem(a: &dyn FileSystem, b: &dyn FileSystem) -> bool {
    std::ptr::eq(
        a as *const dyn FileSystem as *const (),
        b as *const dyn FileSystem as *const (),
    )
}

/// Abstract interactions with the file system
pub trait FileSystem: Send + Sync {
    /// List items in the directory.
    ///
    /// 走査中の項目は `sink` に 1 回以上のバッチで渡す。`cancel` がセットされた場合は
    /// 走査を中断し `Err(AppError::OperationCancelled)` を返してよい（細粒度キャンセル）。
    /// 全件を `Vec` で得たい場合は [`collect_directory`] を使う。
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError>;

    /// Check if path exists
    fn exists(&self, path: &Path) -> bool;

    /// `list_directory` が返した並び順をそのまま表示すべきか（#656）。
    ///
    /// 既定は `false`（表示順ソートを適用）。クラウドセクション（`cloud://`）のような
    /// 固定配置の合成リスティングだけが `true` を返し、呼び出し側は
    /// `sort_in_display_order` を省略する。
    fn preserves_listing_order(&self) -> bool {
        false
    }

    /// Get parent directory
    fn parent(&self, path: &Path) -> Option<PathBuf> {
        path.parent().map(|p| p.to_path_buf())
    }

    /// List available drives
    fn list_drives(&self) -> Result<Vec<String>, AppError>;

    /// Get a single file item by path
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError>;

    /// Get display name for a path
    fn get_display_name(&self, path: &Path) -> Option<String> {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .or_else(|| {
                // For root paths like C:\, return the path string itself
                if path.is_absolute() {
                    Some(path.to_string_lossy().to_string())
                } else {
                    None
                }
            })
    }

    /// 共有リンク等を正規 URL に解決する。解決不要な場合は None を返す。
    /// SharePoint の共有リンク（/:f:/s/ 等）を実際のフォルダー URL に変換するために使う。
    fn resolve_canonical_path(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    /// パスをファイルシステム上の実際の表記（大文字小文字含む）に正規化して返す。
    /// 対応していないファイルシステムでは入力をそのまま返す。
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// Open a path for reading bytes
    fn open_read(&self, _path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Read operation is not supported by this file system",
        )))
    }

    // ========== Capabilities (Accessors) ==========

    /// Get as writable file system if supported
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        None
    }

    /// Get as compressible file system if supported
    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        None
    }

    /// Get as shell actionable file system if supported
    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        None
    }

    /// ネイティブ転送（OS レベルの copy/move）で「実際に作られた宛先」と上書き有無を
    /// 捕捉できる FS を返す。Undo 基盤（#560）が逆操作対象の宛先を正確に知るために使う。
    /// 既定 `None`（捕捉不可＝そのコピー/移動は Undo 対象外）。ローカル FS のみ Some を返す。
    fn as_native_tracked_transfer(&self) -> Option<&dyn NativeTrackedTransfer> {
        None
    }

    /// 削除時に「ごみ箱内に作られた新パス」を捕捉できる FS を返す。Delete の Undo
    /// （ごみ箱からの復元, #563）が復元対象のシェルパスを知るために使う。既定 `None`
    /// （捕捉不可＝その削除は Undo 対象外）。ごみ箱を持つローカル FS のみ Some を返す。
    fn as_native_tracked_delete(&self) -> Option<&dyn NativeTrackedDelete> {
        None
    }

    /// フォルダーの外部変更を監視できる FS を返す（#693）。監視の受け皿（ケイパビリティ）で、
    /// presentation はこれ経由で監視を張る（Win32 watcher への直接依存を排除）。既定 `None`
    /// （監視不可＝呼び出し側は監視なしへフォールバック）。ローカル FS のみ Some を返し、
    /// クラウドは将来 delta/longpoll 実装をここに差し込める。
    fn as_watchable(&self) -> Option<&dyn crate::domain::watcher::WatchableFileSystem> {
        None
    }

    /// VirtualPath を補完して返す。デフォルトはそのまま返す。
    /// Google Drive など、パスに親情報が必要な FS がオーバーライドする。
    fn resolve_virtual_path(&self, path: VirtualPath) -> VirtualPath {
        path
    }
}

/// ネイティブ copy/move で実際に作られたトップレベル宛先 1 件の捕捉結果（#560）。
///
/// `src` は出所のトップレベルパス、`dest` は OS が実際に作成した宛先パス
/// （競合で自動リネームされた場合はリネーム後の実パス）。`overwrote` は既存ファイルを
/// 上書きしたか（上書きが起きた操作は逆操作で旧内容を失うため Undo 対象外。#576）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferDest {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub overwrote: bool,
}

/// ネイティブ転送の実宛先を捕捉できる FS の能力（#560）。
///
/// `copy_items` / `move_items` と同じ操作を行いつつ、トップレベル項目ごとに実際の宛先と
/// 上書き有無（[`TransferDest`]）を返す。Undo 基盤がこの結果から逆操作（宛先の削除/戻し）を
/// 構築する。競合（同名宛先）は OS のネイティブ確認（置換/スキップ/比較）とフォルダーマージに
/// 委ねる（Explorer 準拠, #576）。引数の意味は [`WritableFileSystem::copy_items`] と同じ。
pub trait NativeTrackedTransfer: Send + Sync {
    fn copy_items_tracked(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;

    fn move_items_tracked(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError>;
}

/// 削除時にごみ箱内の新パスを捕捉できる FS の能力（#563）。
///
/// `delete_items` と同じ削除を行いつつ、トップレベル項目ごとに `(元パス, ごみ箱内パス)` を
/// 返す。Delete の Undo 基盤がこの結果からごみ箱内シェルパスへ `restore_items`（undelete
/// verb）を実行する。元パスでは復元できない（消えているため）ので、捕捉したごみ箱内パスが
/// 復元の鍵になる。引数の意味は [`WritableFileSystem::delete_items`] と同じ。
pub trait NativeTrackedDelete: Send + Sync {
    fn delete_items_tracked(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError>;
}

/// 削除でごみ箱に送られたトップレベル項目 1 件の捕捉結果（#563）。
///
/// `src` は削除した元パス（Redo の再削除・進捗表示に使う）、`trash` は OS がごみ箱内に
/// 作成したシェルパス（Undo の復元に使う。`restore_items` が再パースできる形式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashedItem {
    pub src: PathBuf,
    pub trash: PathBuf,
}

/// OS シェルのアクション（実行、プロパティ表示など）を実行するための能力
pub trait ShellActionFileSystem: Send + Sync {
    /// デフォルトのアクション（通常は「開く」）でアイテムを実行します
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// 「編集」アクションでアイテムを開きます
    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// OSのプロパティダイアログを表示します
    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError>;

    /// ごみ箱内のアイテムを元のパスへ復元します（IContextMenu 経由）
    fn restore_items(&self, paths: &[PathBuf], window: Option<isize>) -> Result<(), AppError>;
}

/// Operations that modify the file system
pub trait WritableFileSystem: Send + Sync {
    /// Create a new directory.
    ///
    /// Returns the **real path / id** of the created directory. Path-based file
    /// systems return the input path unchanged; id-based clouds (Google Drive)
    /// return the newly assigned id, which callers must use as the parent of any
    /// children copied into it (a synthesized `{parent}/{name}` path would be an
    /// invalid id there).
    fn create_dir(&self, parent_path: &Path, owner: Option<isize>) -> Result<PathBuf, AppError>;

    /// Whether a file entity must be created (to obtain a write handle / real id)
    /// before bytes can be written via [`open_write`](Self::open_write).
    ///
    /// Default `false` (path-based file systems write directly to the target path).
    /// Id-based clouds (Google Drive) return `true`: the cross-FS copy path then
    /// calls [`create_file`](Self::create_file) first and writes to the returned id.
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// Whether this filesystem can perform a native, same-instance transfer
    /// (server-side / OS-level [`copy_items`](Self::copy_items) /
    /// [`move_items`](Self::move_items)) instead of streaming bytes through
    /// `cross_fs_copy_items`.
    ///
    /// Default `true`. A writable filesystem with no native transfer
    /// implementation returns `false`, which routes even same-instance copies
    /// through the streaming path just like a cross-filesystem copy.
    fn supports_native_transfer(&self) -> bool {
        true
    }

    /// If an item named `name` already exists directly under `dir`, return its
    /// real path / id (the handle to overwrite); otherwise `None`.
    ///
    /// Default `Ok(None)`: path-based file systems rely on the cross-FS copy
    /// orchestrator's generic `exists(synthesized_path)` check instead. Id-based
    /// clouds (Google Drive) override this to list `dir` and match by name,
    /// since a synthesized path is not a valid id (`exists` would always be false).
    fn resolve_existing(&self, _dir: &Path, _name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

    /// Create a new file
    /// Returns the path of the created file
    fn create_file(&self, parent_path: &Path, base_name: &str) -> Result<PathBuf, AppError>;

    /// Rename an item
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError>;

    /// batch delete
    ///
    /// `names` は `paths` と同順の表示名（`names[i]` が `paths[i]` の実名）。進捗ダイアログに
    /// 出す名前として使う。階層パスの FS は `paths` から `file_name()` で実名を導けるため無視
    /// してよいが、Google Drive はフラットな `gdrive://{id}` パスから実名を復元できないため、
    /// 選択時点で保持していた実名をここで受け取り進捗に表示する（#467）。
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// batch copy
    ///
    /// `owner` はネイティブ操作（Win32 `IFileOperation` 等）へ渡す親ウィンドウハンドル。
    /// `conflict` はコピー先に同名ファイルが存在したときの上書き確認を委譲する先（クラウド FS で
    /// 使用。ネイティブ FS は自前の競合 UI を持つため無視してよい）。ジョブ側で 1 つ生成した
    /// `ConflictResolver` を注入することで、「すべて上書き/スキップ」状態をジョブ横断で共有する。
    ///
    /// `names` は `srcs` と同順の表示名。意味は [`delete_items`](Self::delete_items) と同じ（#467）。
    #[allow(clippy::too_many_arguments)]
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// batch move
    ///
    /// 引数の意味は [`copy_items`](Self::copy_items) と同じ。
    #[allow(clippy::too_many_arguments)]
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// duplicate item
    ///
    /// `dest_dir` は複製を配置するフォルダー。階層パスの FS は `src.parent()` から
    /// 導出できるが、Google Drive はフラットな `gdrive://{id}` パスを使い `src.parent()`
    /// が意味を持たないため、複製先フォルダーを明示的に渡す必要がある。
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), AppError>;

    /// Update timestamps of a file or directory
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError>;

    /// Set file attributes
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError>;

    /// Open a path for writing bytes.
    /// `size_hint` is the expected total byte count of the file being written;
    /// implementations may use it to select an optimal upload strategy (e.g.
    /// resumable upload sessions for large files).
    /// `progress_callback` is called with the number of bytes confirmed uploaded
    /// to the server after each chunk. `cancellation_token` allows the upload
    /// to be interrupted between chunks.
    fn open_write(
        &self,
        _path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Write operation is not supported by this file system",
        )))
    }
}

/// Operations for compression and extraction
pub trait CompressibleFileSystem: Send + Sync {
    /// Compress items into a single archive
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;

    /// Extract an archive to a destination
    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    // Two minimal stub types with different Rust types to simulate Local vs SharePoint.
    struct FsA;
    struct FsB;

    impl FileSystem for FsA {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    impl FileSystem for FsB {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn same_arc_clone_is_same_filesystem() {
        let fs: Arc<dyn FileSystem> = Arc::new(FsA);
        let clone = fs.clone();
        assert!(is_same_filesystem(fs.as_ref(), clone.as_ref()));
    }

    #[test]
    fn different_instances_of_same_type_are_not_same_filesystem() {
        // 同じ具象型でも独立に構築されたインスタンスは別 FS として扱う
        // （例: 個人 OneDrive と職場 OneDrive）。これにより別アカウント間コピーが
        // 誤ったサーバーサイド copy ではなくストリーミング経路へフォールバックする。
        let fs1: Arc<dyn FileSystem> = Arc::new(FsA);
        let fs2: Arc<dyn FileSystem> = Arc::new(FsA);
        assert!(!is_same_filesystem(fs1.as_ref(), fs2.as_ref()));
    }

    #[test]
    fn different_types_are_not_same_filesystem() {
        let local: Arc<dyn FileSystem> = Arc::new(FsA);
        let remote: Arc<dyn FileSystem> = Arc::new(FsB);
        assert!(!is_same_filesystem(local.as_ref(), remote.as_ref()));
    }
}
