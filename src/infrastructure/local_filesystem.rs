use crate::domain::archive_format::CompressOptions;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    CompressibleFileSystem, DeleteOutcome, FileItem, FileSystem, ListingSink, NativeCopyOutcome,
    ProgressInfo, ResourceKey, RestoreOutcome, ShellActionFileSystem, TransferDest, TrashedItem,
    WritableFileSystem,
};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::watcher::{DirectoryWatch, FsEvent, WatchableFileSystem};
use crate::infrastructure::code_page;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

pub mod acl;
pub mod archive;
pub mod archive_source;
pub mod crud;
// 管理者だけが書ける場所への書き込みを経路ごとに実際に測るライブ検証（`#[ignore]`、CI 非対象。#1450）。
#[cfg(test)]
mod elevation_probe;
// 展開先が NAS のときの書き出しの再開を実機で測るライブ検証（`#[ignore]`、CI 非対象。#2081）。
#[cfg(test)]
mod extract_nas_probe;
pub mod extract_output;
pub mod link;
mod ntfs_attributes;
pub mod progress_sink;
pub mod query;
pub mod resource_key;
pub mod shell_action;
// ごみ箱の `delete` verb を実際に実行して測るライブ検証（`#[ignore]`、CI 非対象。#1765）。
#[cfg(test)]
mod shell_action_delete_probe;
pub mod total_bytes;
pub mod transfer;
mod unbuffered_read;
// `IFileOperation` が項目ごとの成否をどこまで名乗るかを実際に測るライブ検証
// （`#[ignore]`、CI 非対象。#1904）。
#[cfg(test)]
mod transfer_outcome_probe;
pub mod validation;
pub mod win32_error_codes;
pub mod write_denied;

/// エラー表示用に、パスの並びを名前の並びへ落とす（#1706 / #1720）。
///
/// 上限つきの整形は [`crate::domain::error::summarize_names`] が唯一の作り方。この関数自体も
/// 削除（[`crud`]）と転送（[`transfer`]）の両方から使うので 1 つに寄せる——2 か所に持つと、
/// 片方だけが上限や名前の取り方を変えたときに同じ選択が別の見え方をする。
pub(crate) fn display_names(paths: &[PathBuf]) -> String {
    crate::domain::error::summarize_names(paths.iter().map(|p| {
        p.file_name()
            .unwrap_or(p.as_os_str())
            .to_string_lossy()
            .into_owned()
    }))
}

#[cfg(test)]
#[path = "local_filesystem/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "local_filesystem/reparse_point_tests.rs"]
mod reparse_point_tests;

#[cfg(test)]
#[path = "local_filesystem/acl_tests.rs"]
mod acl_tests;

#[cfg(test)]
#[path = "local_filesystem/long_path_tests.rs"]
mod long_path_tests;

#[cfg(test)]
#[path = "local_filesystem/abnormal_name_tests.rs"]
mod abnormal_name_tests;

pub struct LocalFileSystem {
    /// UTF-8 フラグ未設定の ZIP エントリ名を復号するコードページの決定点（設定
    /// `zip_filename_encoding` ＋ 書庫ごとの上書き）。展開コマンドが使う（#1283 / #1502）。
    ///
    /// 閲覧側（`ZipArchiveProvider`）へ配るのと**同じ `Arc`** を持つ。片方だけに配ると、
    /// 同じ書庫で一覧の名前と展開されるファイル名が食い違う。
    zip_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
}

impl Default for LocalFileSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalFileSystem {
    /// 設定なしで構築する。ZIP エントリ名は UTF-8 として扱う。
    ///
    /// 閲覧側の [`ZipArchiveProvider::default`](crate::infrastructure::zip_provider::ZipArchiveProvider)
    /// と同じ後方互換フォールバックで、ASCII / UTF-8 のファイル名だけで構成された ZIP なら
    /// これで問題なく展開できる。設定を反映するのはアプリ本体（`main.rs`）だけなので、
    /// そこは [`Self::with_zip_encoding`] を使う。
    pub fn new() -> Self {
        Self::with_zip_code_page(code_page::CP_UTF8)
    }

    /// ZIP エントリ名の復号にアプリ共通の [`ArchiveEncoding`] を使って構築する（#1502）。
    ///
    /// [`ArchiveEncoding`]: crate::application::archive_encoding::ArchiveEncoding
    pub fn with_zip_encoding(
        zip_encoding: Arc<crate::application::archive_encoding::ArchiveEncoding>,
    ) -> Self {
        LocalFileSystem { zip_encoding }
    }

    /// 固定のコードページで構築する（テスト用の近道）。書庫ごとの上書きは持たない。
    pub fn with_zip_code_page(zip_code_page: u32) -> Self {
        Self::with_zip_encoding(Arc::new(
            crate::application::archive_encoding::ArchiveEncoding::new(zip_code_page),
        ))
    }
}

/// [`LocalFileSystem::get_display_name`] の本体。既知フォルダーの名前の引き方を `known_folder`
/// として受け取るのは、表が実機の言語で決まる（英語環境では空）ため——偽の表で「既知フォルダー
/// なら表の名前が勝つ」を環境によらず表明できるようにする（#2320）。
fn display_name_of(
    path: &Path,
    known_folder: impl FnOnce(&Path) -> Option<String>,
) -> Option<String> {
    if let Some(name) = known_folder(path) {
        Some(name)
    } else if let Some(name) = path.file_name() {
        Some(name.to_string_lossy().to_string())
    } else if let Some(distro) = crate::domain::virtual_path::wsl_distro_name(path) {
        // WSL の共有ルート（`\\wsl.localhost\Ubuntu`）は file_name() が None なので、
        // 下の分岐だと生の UNC 文字列がタブ名になる。ディストリビューション名を出す（#658）。
        Some(distro)
    } else if path.is_absolute() {
        // C:\ のようなパスの場合、末尾の \ を除いた名前（C:）を返すか、そのまま返す
        let s = path.to_string_lossy().to_string();
        if s.ends_with('\\') && s.len() > 1 {
            Some(s[..s.len() - 1].to_string())
        } else {
            Some(s)
        }
    } else {
        None
    }
}

impl FileSystem for LocalFileSystem {
    /// ローカルの境界パスはそのまま物理パス（#2714）。
    fn item_location(&self, path: &Path) -> Option<VirtualPath> {
        Some(VirtualPath::Physical(path.to_path_buf()))
    }

    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        query::list_directory(path, sink, cancel)
    }

    fn exists(&self, path: &Path) -> bool {
        query::exists(path)
    }

    fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
        query::try_exists(path)
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        query::list_drives()
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        query::get_item(path)
    }

    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        query::real_case_path(path)
    }

    /// 表示名（タブ名など）。既知フォルダー（ダウンロード等）はそのものに限り Explorer と同じ
    /// ローカライズ名を返す（#2320。引くのは起動後 1 回だけ作る表で、ここでは I/O しない）。
    /// **表示専用**——リネーム・比較など名前を同一性に使う経路は `file_name()` を見ること。
    /// 範囲はこの名前を使うタブ名（と閉じたタブ等の派生）。パンくずのセグメントとフライアウトは
    /// 同じ表（`known_folder_names::localized_name`）を直接引く（#2429）。ツリー・一覧の行は
    /// 実フォルダー名のまま。
    fn get_display_name(&self, path: &Path) -> Option<String> {
        display_name_of(
            path,
            crate::infrastructure::known_folder_names::localized_name,
        )
    }

    /// 相手は一覧から手にしている実在の項目なので、他の項目単位の操作と同じ入口を通す
    /// （#1727 / #1728）。`std::fs` に通常形式のまま渡すと `dot.` は隣の `dot` を開く——
    /// **エラーにならず隣の中身が読める**ので、FS 跨ぎコピーは隣のデータを宛先へ書き、
    /// ファイル検証は隣のハッシュをこの項目の署名と並べて表示する（PR#1738 のレビュー P2）。
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        let file = std::fs::File::open(crud::resolved_item_path(path)).map_err(AppError::Io)?;
        Ok(Box::new(file))
    }

    /// キャッシュを迂回して読む（#1387。[`unbuffered_read`] を参照）。パスの解決は
    /// [`open_read`](Self::open_read) と同じ入口を通す——異常名で隣を読まないため。
    fn open_read_for_verify(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        unbuffered_read::open(&crud::resolved_item_path(path)).map_err(AppError::Io)
    }

    fn file_identity(&self, path: &Path) -> Option<crate::domain::file_system::FileIdentity> {
        query::file_identity(path)
    }

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }

    fn fetched_copy_zone(&self, path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        // コピーが元の ADS を持つのと同じく、ファイル自身のマークをそのまま引き継ぐ（#2896）。
        // ローカル FS はシェルで直接開くので開く用の取得には来ないが、取得元として使われた
        // とき（取得ジョブのテストなど）に既定の Internet で偽のマークを付けないための実装。
        crate::infrastructure::zone_identifier::read(path)
    }

    fn as_compressible(&self) -> Option<&dyn CompressibleFileSystem> {
        Some(self)
    }

    fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> {
        Some(self)
    }

    fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> {
        Some(self)
    }

    fn resource_key(&self, path: &Path) -> Option<ResourceKey> {
        Some(resource_key::local_resource_key(path))
    }
}

impl WatchableFileSystem for LocalFileSystem {
    /// ローカルフォルダーの非再帰監視を `ReadDirectoryChangesW`（[`DirectoryWatcher`]）で開始し、
    /// 稼働ハンドルを [`DirectoryWatch`] として返す（#693）。
    ///
    /// 監視ハンドルのオープンはワーカースレッド側で行うため、**呼び出しスレッドでは
    /// ファイルシステムに触らない (#1214)**。ハンドルを開けない（実体のないパス・アクセス不可）
    /// 場合もここでは `Ok` を返し、失敗は `wait_until_armed()` が `false` を返すこと（と
    /// イベントが届かないこと）として現れる。その後はワーカーがオープンをリトライし、一時的な
    /// 失敗からは自力で回復する。`Err`（[`AppError::Io`] へマップ）はスレッド/イベント生成の
    /// 失敗（資源枯渇）のみ。
    ///
    /// [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        let watcher = crate::infrastructure::directory_watcher::DirectoryWatcher::new(
            path, on_change, events, debounce, false,
        )
        .map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "failed to watch directory {path:?}: {e}"
            )))
        })?;
        Ok(Box::new(watcher))
    }

    /// ローカルフォルダーの再帰監視を `ReadDirectoryChangesW`（`bWatchSubtree=TRUE`,
    /// [`DirectoryWatcher`]）で開始する（#2250 M1）。契約・失敗の現れ方は
    /// [`watch`](Self::watch) と同じで、`subtree=true` で張る点のみが違う。
    ///
    /// [`DirectoryWatcher`]: crate::infrastructure::directory_watcher::DirectoryWatcher
    fn watch_subtree(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: std::time::Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> {
        let watcher = crate::infrastructure::directory_watcher::DirectoryWatcher::new(
            path, on_change, events, debounce, true,
        )
        .map_err(|e| {
            AppError::Io(std::io::Error::other(format!(
                "failed to watch directory subtree {path:?}: {e}"
            )))
        })?;
        Ok(Box::new(watcher))
    }
}

impl ShellActionFileSystem for LocalFileSystem {
    fn execute(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::execute(path, window)
    }

    fn edit(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::edit(path, window)
    }

    fn show_properties(&self, path: &Path, window: Option<isize>) -> Result<(), AppError> {
        shell_action::show_properties(path, window)
    }

    fn restore_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (RestoreOutcome, Result<(), AppError>) {
        shell_action::restore_items(paths, window)
    }

    fn restore_all_items(&self, window: Option<isize>) -> (RestoreOutcome, Result<(), AppError>) {
        shell_action::restore_all_items(window)
    }

    fn empty_recycle_bin(&self, window: Option<isize>) -> (DeleteOutcome, Result<(), AppError>) {
        shell_action::empty_recycle_bin(window)
    }

    fn delete_recycle_bin_items(
        &self,
        paths: &[PathBuf],
        window: Option<isize>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        // 復元と同じく純粋なパスベース処理で、`ShellFileSystem` と共有する（#1600）。
        shell_action::delete_recycle_bin_items(paths, window)
    }
}

/// `GetDriveTypeW` が返すリムーバブルドライブの値（`winbase.h` の公開 ABI。windows crate の
/// 定数は別 feature の下にあるため `network_path` と同じくここに置く）。
const DRIVE_REMOVABLE: u32 = 2;
/// `GetDriveTypeW` が返すネットワークドライブの値。
const DRIVE_REMOTE: u32 = 4;

/// パスの置き場所の分類（`supports_virtual_trash` の純粋部分）。
#[derive(Debug, PartialEq, Eq)]
enum PathLocation {
    /// `\\server\share` / `//server/share` / `\\?\UNC\server\share`。
    Unc,
    /// ドライブ文字で始まるパス（`C:\` / `\\?\C:\`）。
    Drive(char),
    /// 相対パス・シェルパーシング名など。判定できない。
    Other,
}

fn classify_location(text: &str) -> PathLocation {
    if let Some(rest) = text
        .strip_prefix(r"\\?\")
        .or_else(|| text.strip_prefix(r"\\.\"))
    {
        // `\\?\UNC\server\share` は UNC の拡張表記。`\\?\C:\...` はローカルのドライブ。
        if rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("UNC\\"))
        {
            return PathLocation::Unc;
        }
        return classify_drive(rest);
    }
    if text.starts_with(r"\\") || text.starts_with("//") {
        return PathLocation::Unc;
    }
    classify_drive(text)
}

fn classify_drive(text: &str) -> PathLocation {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        PathLocation::Drive(bytes[0] as char)
    } else {
        PathLocation::Other
    }
}

/// シェルのごみ箱が使えない場所か。ドライブ種別の取得だけを引数に切り出してあり、CI に
/// ネットワーク / リムーバブルドライブが無くても規則そのものを測れる。
fn location_lacks_recycle_bin(text: &str, drive_type: impl Fn(char) -> u32) -> bool {
    match classify_location(text) {
        PathLocation::Unc => true,
        PathLocation::Drive(letter) => matches!(drive_type(letter), DRIVE_REMOTE | DRIVE_REMOVABLE),
        PathLocation::Other => false,
    }
}

impl WritableFileSystem for LocalFileSystem {
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
        crud::set_attributes(path, attributes).map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn set_attributes_masked(
        &self,
        path: &Path,
        attributes: u32,
        mask: u32,
    ) -> Result<(), AppError> {
        crud::set_attributes_masked(path, attributes, mask)
            .map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        // `crud::create_dir` が実際に作成したパス（正規化済み）をそのまま返す。ドライブ相対
        // （`X:new`）のまま返すと、クロス FS コピーで子項目の親パスとして伝播し、区切りを
        // 欠いたパスへ書きに行って壊れる（#958）。
        //
        // 連結は `join_child` ではなく `Path::join`（#1855）。ここは常に OS のパスなので
        // OS 区切りが正しく、しかも**ドライブ相対を保てるのはこちらだけ**——`join_child` は
        // `X:` を `is_absolute()` 偽と見て `/` で足すため、`X:new`（X のカレント基準）が
        // `X:/new`（X の絶対パス）という別の場所に化ける。
        // アクセス拒否は owner があればシェルの昇格で作り直す（#2344）。それでも残った
        // アクセス拒否は専用の文言へ（#2343）。
        let child = parent_path.join(name);
        crud::create_dir(&child, owner).map_err(|e| write_denied::admin_required_or(e, &child))
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        // `create_dir_impl` と同じ（#2344 / #2343）。
        crud::create_file(parent_path, base_name, owner)
            .map_err(|e| write_denied::admin_required_or(e, parent_path))
    }

    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        rename_with_logging(target, new_name, owner)
    }

    fn rename_without_elevation(&self, target: &Path, new_name: &str) -> Result<(), AppError> {
        // シェル（`IFileOperation`）を通すと保護された場所で確認と UAC が出るので、
        // 直接 API（`MoveFileExW`）で改名する（#2347）。
        crud::rename_without_shell(target, new_name).inspect_err(|e| {
            log::error!(
                "LocalFileSystem::rename_without_elevation: target={target:?}, new_name={new_name}: {e}"
            );
        })
    }

    fn rename_batch(
        &self,
        items: &[(PathBuf, String)],
        intent: crate::domain::file_system::RenameIntent,
        owner: Option<isize>,
        cancel: Option<&AtomicBool>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> crate::domain::file_system::RenameBatchOutcome {
        log::info!("LocalFileSystem::rename_batch: {} items", items.len());
        let outcome = crud::rename_batch(items, intent, owner, cancel, progress);
        match &outcome.error {
            None => log::info!("LocalFileSystem::rename_batch: Success"),
            Some(e) => log::error!(
                "LocalFileSystem::rename_batch: Failed after {} renamed - {}",
                outcome.renamed.len(),
                e
            ),
        }
        outcome
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        // ローカル FS は paths から file_name() で実名を導けるため names は使わない（#467）
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        let (outcome, result) =
            delete_items_with_logging(paths, owner, progress_callback, cancellation_token);
        result.map(|()| outcome.trashed)
    }

    /// 失敗しても消せた分の実績を返す（#1764）。ジョブ層はこちらを呼ぶ——`delete_items` は
    /// `Err` で実績を捨てるため、取りこぼしや途中キャンセルのときに**実際に消えた項目**が
    /// 履歴へ載らない。実体はこの 1 本で、`delete_items` のほうが薄い包み。
    fn delete_items_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        delete_items_with_logging(paths, owner, progress_callback, cancellation_token)
    }

    /// `FOF_ALLOWUNDO` を外して削除するため恒久削除を保証できる（#862）。
    fn supports_permanent_delete(&self) -> bool {
        true
    }

    /// ごみ箱が使えない場所（UNC・ネットワークドライブ・リムーバブル）では通常削除が恒久に
    /// なるので、仮想ごみ箱へ退避する（#1434）。固定ディスクはシェルのごみ箱を使う。
    fn supports_virtual_trash(&self, path: &Path) -> bool {
        location_lacks_recycle_bin(&path.to_string_lossy(), |letter| {
            let root = windows::core::HSTRING::from(format!("{letter}:\\"));
            // SAFETY: `root` は null 終端 UTF-16。`GetDriveTypeW` はマウント情報を引くだけで、
            // 失敗時も種別値を返し、未装着のドライブでもダイアログを出さない。
            unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(&root) }
        })
    }

    /// ボリュームをまたぐ移動はシェルがコピーと削除で行う（#2621）。判定は
    /// [`move_rewrites_data`]（項目ごとに解く。理由は同関数）。
    fn native_move_rewrites_data(&self, srcs: &[PathBuf], dest: &Path) -> bool {
        move_rewrites_data(srcs, dest, &acl::volume_identity_of)
    }

    /// `crud::create_file` は `create_new` で開くので、既存があれば `AlreadyExists` で止まる（#1391）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    /// ごみ箱送りは `IFileOperation`＝シェル経由なので、シェルで指せない名前の項目は送れない
    /// （#1706）。判定は名前の形だけで決まり、ディスクには触らない。
    fn can_move_to_trash(&self, path: &Path) -> bool {
        !crate::infrastructure::win32_path::has_shell_unaddressable_component(path)
    }

    fn delete_items_permanently(
        &self,
        paths: &[PathBuf],
        // ローカル FS は paths から file_name() で実名を導けるため names は使わない（#467）
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        delete_items_permanently_with_logging(paths, owner, progress_callback, cancellation_token).1
    }

    /// 恒久削除の「失敗しても実績を返す」版（#1764）。既定は `delete_items_permanently` へ
    /// 委譲するだけなので、`FOF_ALLOWUNDO` を外すこちらでも**部分実績**を返せるよう override する。
    fn delete_items_permanently_partial(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (DeleteOutcome, Result<(), AppError>) {
        delete_items_permanently_with_logging(paths, owner, progress_callback, cancellation_token)
    }

    fn delete_permanently_without_elevation(&self, paths: &[PathBuf]) -> Result<(), AppError> {
        // 2 パス目（昇格の再試行。#1450）を行わない恒久削除（#2368）。
        crud::delete_items_permanently_without_elevation(paths).inspect_err(|e| {
            log::error!(
                "LocalFileSystem::delete_permanently_without_elevation: paths={paths:?}: {e}"
            );
        })
    }

    fn copy_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        // 上書きの選択そのものは Win32 IFileOperation が自前の競合 UI で行うため delegate は
        // 使わない。代わりに「実行前に承認済みか」（#940）と「無人モードの既定動作」（#1448）を
        // 読み、`ConflictHandling` へ落としてシェルのフラグへ翻訳する（承認済み・無人のときに
        // 確認 UI を出すと、応答する者のいないダイアログが待ち続ける）。
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let (outcome, result) = copy_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
            false,
        );
        result.map(|()| outcome.dests)
    }

    /// 失敗しても転送済みの実績を返す（#1720）。ジョブ層はこちらを呼ぶ——`copy_items` は
    /// `Err` で実績を捨てるため、取りこぼしや途中キャンセルのときに**実際に転送された項目**が
    /// 履歴へ載らない。実体はこの 1 本で、`copy_items` のほうが薄い包み。
    ///
    /// 再現したフォルダーの日時（#1854）は載せない。シェル転送は途中経過を覗けず、器を作るのも
    /// OS なので、ジョブ層が転送**前**に採った相対セグメント列から書き戻す（合成したパスがその
    /// まま宛先を指せる FS なので成立する）。
    fn copy_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
        collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        copy_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
            collect_verify_pairs,
        )
    }

    fn move_items(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        let (outcome, result) = move_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
        );
        result.map(|()| outcome.dests)
    }

    /// 失敗しても転送済みの実績を返す（#1720）。意図は [`copy_items_partial`] と同じ。
    ///
    /// [`copy_items_partial`]: crate::domain::file_system::WritableFileSystem::copy_items_partial
    fn move_items_partial(
        &self,
        srcs: &[PathBuf],
        _names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        move_items_with_logging(
            srcs,
            dest_names,
            dest,
            owner,
            progress_callback,
            cancellation_token,
            transfer::ConflictHandling::of(conflict),
        )
    }

    /// 転送後の DACL 調整（#1583）。実体は [`acl`] にある。
    ///
    /// ローカル FS だけがこれを override する——アクセス権を持つのがここだけだから。既定
    /// 実装（何もしない）に乗ったままなら、クラウド / 接続型で設定が有効でも黙って無視される。
    fn adjust_transfer_acl(
        &self,
        dests: &[TransferDest],
        action: &crate::domain::acl::AclAction,
    ) -> (Vec<crate::domain::acl::AclSnapshot>, Result<(), AppError>) {
        acl::adjust_transfer_acl(dests, action)
    }

    fn remove_empty_dir(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::EmptyDirRemoval, AppError> {
        crud::remove_empty_dir(path).map(|()| crate::domain::file_system::EmptyDirRemoval::Removed)
    }

    fn duplicate_item(
        &self,
        src: &Path,
        // 階層パスのため複製先は `src.parent()` から導出する（`dest_dir` は不要）。
        _dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        transfer::duplicate_item(src, new_name, owner, cancellation_token)
    }

    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
        crud::update_timestamps(path, created, modified, accessed, owner)
            .map_err(|e| write_denied::admin_required_or(e, path))
    }

    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        // ローカル FS は SetFileTime で作成/更新/アクセスの 3 種すべて設定できる（#939）。
        crate::domain::file_system::TimestampSupport::All
    }

    fn supports_attribute_change(&self) -> bool {
        // ローカル FS のみ SetFileAttributes で属性を変更できる（#939）。
        true
    }

    fn supports_zone_identifier_removal(&self) -> bool {
        // ローカル FS のみ Zone.Identifier（ADS）を持てる（#1373）。
        true
    }

    fn remove_zone_identifier(&self, path: &Path) -> Result<bool, AppError> {
        crud::remove_zone_identifier(path)
    }

    fn supports_link_creation(&self) -> bool {
        true
    }

    fn create_link(
        &self,
        dest_dir: &Path,
        name: &str,
        target: &Path,
        kind: crate::domain::link::LinkKind,
    ) -> Result<PathBuf, AppError> {
        // 直接の書き込みなので昇格できない。アクセス拒否は専用の文言へ（#2343）。
        link::create_link(dest_dir, name, target, kind)
            .map_err(|e| write_denied::admin_required_or(e, &dest_dir.join(name)))
    }

    fn read_timestamps(
        &self,
        path: &Path,
    ) -> Result<crate::domain::file_system::FileTimestamps, AppError> {
        crud::read_timestamps(path)
    }

    fn open_write(
        &self,
        path: &Path,
        _size_hint: Option<u64>,
        _progress_callback: Option<std::sync::Arc<dyn Fn(u64) + Send + Sync>>,
        _cancellation_token: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // Create a new file or truncate existing
        // 読み側（`open_read`）と同じ入口を通す（#1727 / #1728）。通常形式のままだと、宛先が
        // `dot.` のとき**隣の `dot` を truncate して書く**——書いた先が違うので転送は成功に
        // 見えるのに、利用者のファイルが 1 つ壊れる。
        let resolved = crud::resolved_item_path(path);
        let file = std::fs::File::create(&resolved).map_err(|e| {
            // 使用中で名指しできれば専用の型（#1348）。残るアクセス拒否は専用の文言へ（#2343）。
            // 名指すのは `path`——`resolved` は `\\?\` 付きの形で、文言にそのまま出る（実測）。
            let code = e.raw_os_error().map(|c| c as u32);
            crud::in_use_error(code, &resolved)
                .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path))
        })?;
        Ok(Box::new(file))
    }

    fn open_overwrite_existing(
        &self,
        path: &Path,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        // `File::create` は CREATE_ALWAYS で、隠し属性のファイルにはアクセス拒否になり、成功しても
        // 属性を消す。ここは TRUNCATE_EXISTING（create しない）なので、属性・ACL・作成日時・
        // 代替データストリームを保ち、無いパスは作らずに失敗する（#1369）。入口は `open_write` と同じ。
        let resolved = crud::resolved_item_path(path);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&resolved)
            .map_err(|e| {
                let code = e.raw_os_error().map(|c| c as u32);
                crud::in_use_error(code, &resolved)
                    .unwrap_or_else(|| write_denied::admin_required_or(AppError::Io(e), path))
            })?;
        Ok(Box::new(file))
    }
}

impl CompressibleFileSystem for LocalFileSystem {
    fn compress_items(
        &self,
        srcs: &[PathBuf],
        dest: &Path,
        options: &CompressOptions,
        owner: Option<isize>,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        archive::compress_items(
            srcs,
            dest,
            options,
            owner,
            progress_callback,
            cancellation_token,
        )
    }

    fn extract_items(
        &self,
        src: &Path,
        dest: &Path,
        owner: Option<isize>,
        password_source: crate::domain::file_system::PasswordSource<'_>,
        options: crate::domain::archive_format::ExtractOptions,
        progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        archive::extract_items(
            src,
            dest,
            owner,
            // 書庫ごとの上書き（#1502）は展開でも効く。閲覧側は同じ `ArchiveEncoding` を
            // 同じ `src` で引くため、一覧に出ていた名前がそのまま書き出される。
            self.zip_encoding.code_page_for(src),
            password_source,
            options,
            progress_callback,
            cancellation_token,
        )
    }
}

// ロギングを伴うラッパー関数
fn rename_with_logging(
    target: &Path,
    new_name: &str,
    owner: Option<isize>,
) -> Result<(), AppError> {
    log::info!(
        "LocalFileSystem::rename: target={:?}, new_name={}",
        target,
        new_name
    );
    match crud::rename(target, new_name, owner) {
        Ok(_) => {
            log::info!("LocalFileSystem::rename: Success");
            Ok(())
        }
        Err(e) => {
            log::error!("LocalFileSystem::rename: Failed - {}", e);
            Err(e)
        }
    }
}

fn delete_items_with_logging(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    log::info!("LocalFileSystem::delete_items: paths={:?}", paths);
    let (outcome, result) =
        crud::delete_items_partial(paths, owner, progress_callback, cancellation_token);
    match &result {
        Ok(()) => log::info!("LocalFileSystem::delete_items: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::delete_items: Failed - {} (deleted_any={})",
            e,
            outcome.deleted_any
        ),
    }
    (outcome, result)
}

fn delete_items_permanently_with_logging(
    paths: &[PathBuf],
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
) -> (DeleteOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::delete_items_permanently: paths={:?}",
        paths
    );
    let (outcome, result) =
        crud::delete_items_permanently_partial(paths, owner, progress_callback, cancellation_token);
    match &result {
        Ok(()) => log::info!("LocalFileSystem::delete_items_permanently: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::delete_items_permanently: Failed - {} (deleted_any={})",
            e,
            outcome.deleted_any
        ),
    }
    (outcome, result)
}

#[allow(clippy::too_many_arguments)]
fn copy_items_with_logging(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: transfer::ConflictHandling,
    collect_verify_pairs: bool,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::copy_items: srcs={:?}, dest={:?}",
        srcs,
        dest
    );
    let (outcome, result) = transfer::copy_items_partial(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
        collect_verify_pairs,
    );
    match &result {
        Ok(()) => log::info!("LocalFileSystem::copy_items: Success"),
        // 失敗しても転送済みの件数を残す（#1720）。「失敗＝何も起きていない」ではない。
        Err(e) => log::error!(
            "LocalFileSystem::copy_items: Failed - {} ({} 件は転送済み)",
            e,
            outcome.dests.len()
        ),
    }
    (outcome, result)
}

/// `srcs` を `dest` へ移すとシェルが中身を書き直す（コピー＋削除になる）か（#2621）。
///
/// **項目ごとに解く。** 同じ親の兄弟でも、マウントしたフォルダー / ジャンクションは別の
/// ボリュームに解決される（`transfer_keys` の doc と同じ理由）。1 件でも宛先と違えば真。
/// 解決できなければ真に倒す——誤りが「遅い移動」で済む側。
///
/// `identity` は [`acl::volume_identity_of`]。テストが差し替えられるよう引数で受ける。
fn move_rewrites_data(
    srcs: &[PathBuf],
    dest: &Path,
    identity: &dyn Fn(&Path) -> Option<Vec<u16>>,
) -> bool {
    let Some(dest_volume) = identity(dest) else {
        return true;
    };
    srcs.iter()
        .any(|src| identity(src).is_none_or(|v| v != dest_volume))
}

fn move_items_with_logging(
    srcs: &[PathBuf],
    dest_names: Option<&[Option<String>]>,
    dest: &Path,
    owner: Option<isize>,
    progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    handling: transfer::ConflictHandling,
) -> (NativeCopyOutcome, Result<(), AppError>) {
    log::info!(
        "LocalFileSystem::move_items: srcs={:?}, dest={:?}",
        srcs,
        dest
    );
    let (outcome, result) = transfer::move_items_partial(
        srcs,
        dest_names,
        dest,
        owner,
        progress_callback,
        cancellation_token,
        handling,
    );
    match &result {
        Ok(()) => log::info!("LocalFileSystem::move_items: Success"),
        Err(e) => log::error!(
            "LocalFileSystem::move_items: Failed - {} ({} 件は転送済み)",
            e,
            outcome.dests.len()
        ),
    }
    (outcome, result)
}
