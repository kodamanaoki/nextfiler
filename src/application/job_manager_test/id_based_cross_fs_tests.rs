//! ID ベース宛先 FS（Google Drive 相当）へのクロス FS コピー検証。
//!
//! 階層パスを持たず不透明な file_id でアイテムを識別する FS では、合成パス
//! (`{parent}/{name}`) が無効 id になる。`requires_create_before_write` /
//! `resolve_existing` / `create_dir` の実 id 戻り値という能力で、
//! `create_file`→`open_write(実 id)` と入れ子の親伝播が正しく機能することを確認する。

use super::super::cross_fs_copy_items;
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, ProgressInfo, TransferDest, TrashedItem, WritableFileSystem,
};
use crate::domain::job_ui::ConflictResolver;
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::file_system_mock::CallLog;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Google Drive 相当の ID ベース宛先 FS を模倣するモック。
///
/// - `requires_create_before_write()` = true（書き込み前に実体を作る）。
/// - `create_dir` / `create_file` は入力パスではなく **新しい実 id**（`ID::{name}`）を返す。
/// - `resolve_existing` は名前→実 id のマップで既存を解決する。
/// - ログ・書き込みは内部 `MockFileSystem` へ委譲する。
pub(super) struct GdMockFs {
    inner: Arc<MockFileSystem>,
    /// 名前 → 既存アイテムの実 id。`resolve_existing` がこれを引く。
    existing: Mutex<HashMap<String, PathBuf>>,
}

impl GdMockFs {
    pub(super) fn new(inner: Arc<MockFileSystem>) -> Self {
        Self {
            inner,
            existing: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn with_existing(self, name: &str, id: &str) -> Self {
        self.existing
            .lock()
            .unwrap()
            .insert(name.to_string(), PathBuf::from(id));
        self
    }
}

impl FileSystem for GdMockFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for GdMockFs {
    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let _ = self.inner.create_dir(path, name, owner); // ログ記録のため委譲
        // 実 id は**渡された名前**から作る（#1855）。`path.file_name()` で割り戻す形だと、
        // 名前に `/` を含むフラット id 系（Google Drive）の振る舞いをモックが再現できない。
        Ok(PathBuf::from(format!("ID::{name}")))
    }
    fn create_file(
        &self,
        dir: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        let _ = self.inner.create_file(dir, name, owner); // ログ記録のため委譲
        Ok(PathBuf::from(format!("ID::{name}")))
    }
    fn requires_create_before_write(&self) -> bool {
        true
    }
    fn resolve_existing(&self, _dir: &Path, name: &str) -> Result<Option<PathBuf>, AppError> {
        Ok(self.existing.lock().unwrap().get(name).cloned())
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }

    // ─── 以降はテストで未使用。内部モックへ委譲する ───
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.copy_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    /// 能力宣言も内部モックのものをそのまま出す（Google Drive は `ModifiedOnly`, #939）。
    /// これを既定の `None` のままにすると、フォルダーの更新日時の復元（#1486）が
    /// 「宛先が受け付けない」として静かに素通りし、検証にならない。
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        self.inner.timestamp_change_support()
    }
}

fn no_op_progress(_: ProgressInfo) {}

/// テスト用: 常に Overwrite で `cross_fs_copy_items` を呼び、outcomes を破棄して Result を返す。
fn run_gd_copy(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    run_gd_copy_with(srcs, src_fs, dest_dir, dest_fs, false)
}

/// [`run_gd_copy`] のフォルダー更新日時保持あり版（#1486）。
fn run_gd_copy_preserving_dir_times(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    run_gd_copy_with(srcs, src_fs, dest_dir, dest_fs, true)
}

/// [`run_gd_copy`] の衝突時の選択を差し替えられる版（#1878）。
fn run_gd_copy_choosing(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    choice: OverwriteChoice,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

fn run_gd_copy_with(
    srcs: Vec<PathBuf>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    preserve_dir_timestamps: bool,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_dir,
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        preserve_dir_timestamps,
        None,
        None,
    );
    result
}

fn open_write_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(p, _) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// `create_dir` が作りに行った場所（`(親, 名前)` を連結した綴り）。
fn create_dir_paths(calls: &[CallLog]) -> Vec<PathBuf> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(p, n)),
            _ => None,
        })
        .collect()
}

/// `create_dir` へ渡った `(親, 名前)` の対そのもの（#1855）。連結した綴りでは、名前に区切りが
/// 含まれるときにどう割れたかが見えない。
fn create_dir_calls(calls: &[CallLog]) -> Vec<(PathBuf, String)> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some((p.clone(), n.clone())),
            _ => None,
        })
        .collect()
}

fn create_file_calls(calls: &[CallLog]) -> Vec<(PathBuf, String)> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateFile(dir, name) => Some((dir.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

// -------------------------------------------------------------------------
// Test 1: Local → ID ベース宛先（ファイル単体）
// create_file で実 id を得てから open_write(実 id) されることを検証する。
// 合成パスへ open_write してはならない（#447 の 404 の原因）。
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_file_copy() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\doc.txt");
    let content = b"id-based upload".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    // 宛先フォルダーは不透明な file_id
    let dest_dir = PathBuf::from("FOLDER_ROOT");

    let result = run_gd_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();

    // create_file が宛先フォルダー id 直下に対して呼ばれる
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("FOLDER_ROOT"), "doc.txt".to_string())],
        "create_file が宛先フォルダー id へ呼ばれるべき"
    );

    // open_write は create_file が返した実 id に対して行われる（合成パスではない）
    let writes = open_write_paths(&calls);
    assert!(
        writes.contains(&PathBuf::from("ID::doc.txt")),
        "open_write は実 id に対して行われるべき; got: {:?}",
        writes
    );
    assert!(
        !writes.contains(&PathBuf::from("FOLDER_ROOT\\doc.txt")),
        "合成パスへ open_write してはならない; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("ID::doc.txt"))
        .expect("実 id 宛にデータが書き込まれるべき");
    assert_eq!(written, content);
}

// -------------------------------------------------------------------------
// Test 2: Local 入れ子ディレクトリ → ID ベース宛先
// create_dir が返す実 id が子の親として伝播することを検証する。
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_nested_dir_copy() {
    let src = MockFileSystem::new(vec![]);

    let parent = PathBuf::from("C:\\src\\parent");
    let child = PathBuf::from("C:\\src\\parent\\child");
    let file = PathBuf::from("C:\\src\\parent\\child\\file.txt");
    let content = b"nested".to_vec();

    src.mark_as_dir(parent.clone());
    src.mark_as_dir(child.clone());
    src.set_directory_listing(
        parent.clone(),
        vec![FileItem::new(
            "child".to_string(),
            child.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        child.clone(),
        vec![FileItem::new(
            "file.txt".to_string(),
            file.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(file.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let dest_dir = PathBuf::from("ROOT");

    let result = run_gd_copy(vec![parent], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let dirs = create_dir_paths(&calls);

    // parent は宛先フォルダー id 直下に作成される
    assert!(
        dirs.iter().any(|p| p.parent() == Some(Path::new("ROOT"))),
        "parent は ROOT 直下に作成されるべき; got: {:?}",
        dirs
    );
    // child は parent の「実 id」(ID::parent) 直下に作成される（親伝播）
    assert!(
        dirs.iter()
            .any(|p| p.parent() == Some(Path::new("ID::parent"))),
        "child は parent の実 id 直下に作成されるべき; got: {:?}",
        dirs
    );

    // file は child の「実 id」(ID::child) 直下へ create_file される（親伝播）
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("ID::child"), "file.txt".to_string())],
        "file は child の実 id 直下へ create_file されるべき"
    );

    // open_write は file の実 id に対して行われる
    let writes = open_write_paths(&calls);
    assert!(
        writes.contains(&PathBuf::from("ID::file.txt")),
        "open_write は file の実 id に対して行われるべき; got: {:?}",
        writes
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("ID::file.txt"))
        .expect("実 id 宛にデータが書き込まれるべき");
    assert_eq!(written, content);
}

// -------------------------------------------------------------------------
// Test 2b: 名前に区切りを含むフォルダー → ID ベース宛先（#1855）
// `(親, 名前)` の対がそのまま届き、配下は器の実 id を親にすること。
// -------------------------------------------------------------------------

/// クロス FS コピーは **`create_dir` へ `(親, 名前)` を分けて渡す**（#1855）。
///
/// 連結してから割り戻す形だったころは、名前に `/` を含むフォルダーが「名前 `b`・親
/// `FOLDER_ROOT/a`」へ割れて、フラット id 系の宛先では実在しない親 id を指していた。ここで
/// `create_dir_calls`（連結前の対）を見るのが要点——`create_dir_paths` のように連結して比べると、
/// **割れていても連結し直せば同じ綴りに戻る**ので変異が素通りする。
///
/// 配下の `create_file` が器の実 id（`ID::a/b`）を親に取るところまで見るのは、親 id が壊れれば
/// 配下も道連れになるため。
#[test]
fn cross_fs_copy_passes_a_name_with_a_separator_unjoined() {
    let src = MockFileSystem::new(vec![]);

    let top = PathBuf::from("C:\\src");
    // 出所のパスは区切りを持てない（Windows の `Path`）ので、**一覧が返す名前**のほうに
    // 区切りを持たせる。Drive の Web UI で作られた `a/b` を列挙したときと同じ形。
    let dir = PathBuf::from("C:\\src\\a_b");
    let file = PathBuf::from("C:\\src\\a_b\\file.txt");
    let content = b"separator".to_vec();

    src.mark_as_dir(top.clone());
    src.mark_as_dir(dir.clone());
    src.set_item_name(dir.clone(), "a/b");
    src.set_directory_listing(
        top.clone(),
        vec![FileItem::new(
            "a/b".to_string(),
            dir.clone(),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    src.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "file.txt".to_string(),
            file.clone(),
            FileType::File,
            content.len() as u64,
            None,
            0,
        )],
    );
    src.set_read_data(file.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![top], src_fs, PathBuf::from("FOLDER_ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    assert_eq!(
        create_dir_calls(&calls),
        vec![
            (PathBuf::from("FOLDER_ROOT"), "src".to_string()),
            (PathBuf::from("ID::src"), "a/b".to_string()),
        ],
        "`(親 id, 名前)` の対がそのまま届くべき（連結して割り戻さない）"
    );
    assert_eq!(
        create_file_calls(&calls),
        vec![(PathBuf::from("ID::a/b"), "file.txt".to_string())],
        "配下は器の実 id を親に取るべき"
    );
}

// -------------------------------------------------------------------------
// Test 3: 同名既存への上書き — resolve_existing で重複を生成しない
// 既存 id へ直接 open_write し、create_file（新規 id）は呼ばれない。
// -------------------------------------------------------------------------
#[test]
fn test_local_to_id_based_overwrite_no_duplicate() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\dup.txt");
    let content = b"overwrite payload".to_vec();
    src.set_read_data(file_path.clone(), content.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    // 既存ファイル dup.txt → 実 id "EXISTING_ID"
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("dup.txt", "EXISTING_ID"));

    let dest_dir = PathBuf::from("ROOT");

    let result = run_gd_copy(vec![file_path], src_fs, dest_dir, dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();

    // 新規 id を作らない（重複防止）
    assert!(
        create_file_calls(&calls).is_empty(),
        "上書き時は create_file を呼んではならない; got: {:?}",
        create_file_calls(&calls)
    );

    // 既存 id へ直接書き込む
    let writes = open_write_paths(&calls);
    assert_eq!(
        writes,
        vec![PathBuf::from("EXISTING_ID")],
        "open_write は既存 id に対して 1 回だけ行われるべき"
    );

    let written = dest_inner
        .get_write_data(&PathBuf::from("EXISTING_ID"))
        .expect("既存 id 宛に上書きされるべき");
    assert_eq!(written, content);
}

/// ID ベース宛先でも、作ったフォルダーの更新日時は戻せる（#1486）。
///
/// 書き戻し先は **`create_dir` が返した実 id**（`ID::parent` / `ID::child`）でなければならない。
/// 転送前に採った相対セグメント列を宛先へ連結する形（ネイティブ経路の採り方）だと、ここでは
/// `ROOT/parent` のような**無効な id** になり、実体には届かない——だからストリーミング経路は
/// 収集をループの中で行う。
#[test]
fn test_id_based_dest_restores_dir_times_on_real_ids() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = MockFileSystem::new(vec![]).item_last_modified(stamp);

    let parent = PathBuf::from("C:\\src\\parent");
    let child = PathBuf::from("C:\\src\\parent\\child");

    src.mark_as_dir(parent.clone());
    src.mark_as_dir(child.clone());
    src.set_directory_listing(
        parent.clone(),
        vec![FileItem::new(
            "child".to_string(),
            child.clone(),
            FileType::Directory,
            0,
            Some(stamp),
            0,
        )],
    );
    src.set_directory_listing(child.clone(), vec![]);

    let dest_inner = Arc::new(
        MockFileSystem::new(vec![])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result =
        run_gd_copy_preserving_dir_times(vec![parent], src_fs, PathBuf::from("ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let touched: Vec<PathBuf> = dest_inner
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p),
            _ => None,
        })
        .collect();
    // 深いほうが先。合成パス（`ROOT/parent` 等）は 1 つも出てはならない。
    assert_eq!(
        touched,
        vec![PathBuf::from("ID::child"), PathBuf::from("ID::parent")],
        "実 id へ、深いほうから書き戻すべき; got: {:?}",
        touched
    );
}

/// ID ベース宛先では、**ファイル**の更新日時も `create_file` が返した実 id へ書く（#1827）。
///
/// 合成パス（`ROOT/a.txt`）は Google Drive では無効な id で、そこへ書いても実体には届かない
/// ——`open_write` の宛先と同じ値を使わなければならない。ここが割れると、バイトは正しい
/// 実体へ載るのに日時だけ届かない（しかもベストエフォートなのでエラーは出ない）という、
/// 最も気付きにくい形になる。
///
/// 設定はオフ（フォルダーの保持を頼んでいない）。ファイル側は設定に依らないことも同時に見る。
#[test]
fn test_id_based_dest_stamps_files_on_the_real_id() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = MockFileSystem::new(vec![]).item_last_modified(stamp);

    let file = PathBuf::from("C:\\src\\a.txt");
    src.set_read_data(file.clone(), b"hello".to_vec());

    let dest_inner = Arc::new(
        MockFileSystem::new(vec![])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![file], src_fs, PathBuf::from("ROOT"), dest_fs);
    assert!(result.is_ok(), "copy failed: {:?}", result);

    let calls = dest_inner.get_calls();
    let touched: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        touched,
        vec![PathBuf::from("ID::a.txt")],
        "実 id へ書き戻すべき; got: {:?}",
        touched
    );
    // 書き込みと同じ宛先であること。別々の値になっていたら上の等値だけでは気付けない。
    let written_to: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(p, _) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        written_to, touched,
        "書き込み先と日時の宛先が食い違っている"
    );
}

/// 出所を開けなかったら、宛先に**器を作らない**（#1878）。
///
/// フラット id 系（Box / Google Drive）は `open_write` に実 id が要るので書き込み先の実体を
/// 先に作る。それを `open_read` より前に置くと、Google Drive のネイティブ形式（#1868）や
/// Box の `web_link`（#1864）のように**本体バイトを持たない項目**をコピーしたとき、名前まで
/// 正しい 0 バイトのファイルだけが宛先に残る——利用者からは「コピーできたが中身が空」に見え、
/// 失敗したことすら伝わらない。#1864 は `open_read` の遅延をやめて `open_write` より前に失敗を
/// 出したが、`create_file` はさらにその手前にあるので届いていなかった（宛先がローカルだと
/// `open_write` が `File::create` で `open_read` の後にあるため、そこだけ見ると直って見える）。
///
/// 見るのは `create_file` が **1 回も呼ばれないこと**。「書き込みが無い」（`open_write` が 0 回）
/// では足りない——器は `create_file` だけで出来上がる。
#[test]
fn test_id_based_dest_creates_nothing_when_source_cannot_be_read() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\native.gdoc");
    // 本体バイトを持たない項目。`read_data` は仕込まない。
    src.set_open_read_unsupported(file_path.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner.clone()));

    let result = run_gd_copy(vec![file_path], src_fs, PathBuf::from("ROOT"), dest_fs);

    assert!(
        matches!(result, Err(AppError::Unsupported)),
        "出所の失敗がそのまま伝播すべき; got: {:?}",
        result
    );

    let calls = dest_inner.get_calls();
    assert!(
        create_file_calls(&calls).is_empty(),
        "読めない項目に対して器を作ってはならない; got: {:?}",
        create_file_calls(&calls)
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "書き込みも行われないはず; got: {:?}",
        open_write_paths(&calls)
    );
}

/// 「両方残す」で別名を採る経路でも器を作らない（#1878）。
///
/// `create_file` の呼び出しは 2 か所ある——衝突しなかった経路と、衝突を「両方残す」（#801）で
/// 解いて別名を採番した経路。**対で入った分岐が対でテストされているとは限らない**ので、
/// 採番したほうも独立に見る。上書き（`Overwrite`）は既存の実 id をそのまま使うため新しい器は
/// 増えず、その契約は `test_local_to_id_based_overwrite_no_duplicate` が既に固定している。
#[test]
fn test_id_based_dest_creates_nothing_for_keep_both_when_source_cannot_be_read() {
    let src = MockFileSystem::new(vec![]);
    let file_path = PathBuf::from("C:\\local\\link.txt");
    src.set_open_read_unsupported(file_path.clone());

    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    // 宛先に同名が居る＝衝突する。選択は「両方残す」なので、採番した別名で新規に作る腕を通る。
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("link.txt", "EXISTING_ID"));

    let result = run_gd_copy_choosing(
        vec![file_path],
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        OverwriteChoice::KeepBoth,
    );

    assert!(
        matches!(result, Err(AppError::Unsupported)),
        "出所の失敗がそのまま伝播すべき; got: {:?}",
        result
    );

    let calls = dest_inner.get_calls();
    assert!(
        create_file_calls(&calls).is_empty(),
        "別名でも器を作ってはならない; got: {:?}",
        create_file_calls(&calls)
    );
    assert!(
        open_write_paths(&calls).is_empty(),
        "書き込みも行われないはず; got: {:?}",
        open_write_paths(&calls)
    );
}

/// `Top/a.txt` と `Top/S/b.txt` を持つ出所の木（#2531）。
fn descendants_source_tree() -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    let top = PathBuf::from("C:\\src\\Top");
    let sub = PathBuf::from("C:\\src\\Top\\S");
    let a = PathBuf::from("C:\\src\\Top\\a.txt");
    let b = PathBuf::from("C:\\src\\Top\\S\\b.txt");
    src.mark_as_dir(top.clone());
    src.mark_as_dir(sub.clone());
    src.set_directory_listing(
        top,
        vec![
            FileItem::new("a.txt".to_string(), a.clone(), FileType::File, 1, None, 0),
            FileItem::new(
                "S".to_string(),
                sub.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ],
    );
    src.set_directory_listing(
        sub,
        vec![FileItem::new(
            "b.txt".to_string(),
            b.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(a, b"a".to_vec());
    src.set_read_data(b, b"b".to_vec());
    src
}

fn copy_descendants_tree(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
) -> Vec<super::super::ItemOutcome> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        dest_fs,
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "copy failed: {:?}", result);
    outcomes
}

fn landing(src: &str, dest: &str, rel: &[&str]) -> super::super::DescendantLanding {
    super::super::DescendantLanding {
        src: PathBuf::from(src),
        dest: PathBuf::from(dest),
        rel_dir: rel.iter().map(|s| s.to_string()).collect(),
    }
}

fn sorted_by_src(
    mut v: Vec<super::super::DescendantLanding>,
) -> Vec<super::super::DescendantLanding> {
    v.sort_by(|x, y| x.src.cmp(&y.src));
    v
}

/// ID ベースの宛先へ運ぶと、配下の各項目の出所・実際の着地（実 id）・`rel_dir` が実績に載る
/// （#2531）。フラット ID では子の境界パスが親の配下にならず、パスから導けないため。
/// 落ちる条件: 配下を記録しない／着地に合成パスを入れる／`rel_dir` がずれる。
#[test]
fn cross_fs_copy_records_descendants_when_an_end_is_id_based() {
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(dest_inner));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing("C:\\src\\Top\\S", "ID::S", &["Top"]),
            landing("C:\\src\\Top\\a.txt", "ID::a.txt", &["Top"]),
            landing("C:\\src\\Top\\S\\b.txt", "ID::b.txt", &["Top", "S"]),
        ]),
        "S / a.txt / b.txt が実 id の着地と rel_dir 付きで載るべき"
    );
}

/// 出所が ID ベースで宛先がパス型でも記録する（#2531）。判定は両端のどちらかで足りる。
#[test]
fn cross_fs_copy_records_descendants_when_only_the_source_is_id_based() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(GdMockFs::new(Arc::new(descendants_source_tree())));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(
        outcomes[0].descendants.len(),
        3,
        "出所だけが ID ベースでも配下 3 件を記録するべき: {:?}",
        outcomes[0].descendants
    );
}

/// 両端がパス型なら配下を記録しない（#2531）。子のキーは親のキーの配下になり接頭辞で拾えるので、
/// 数万件の転送で使わない対をためない。落ちる条件: 判定なしに常に記録する。
#[test]
fn cross_fs_copy_does_not_record_descendants_between_path_based_fs() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(
            outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { .. }
        ),
        "{:?}",
        outcomes[0].kind
    );
    assert!(
        outcomes[0].descendants.is_empty(),
        "パス型どうしでは空のはず: {:?}",
        outcomes[0].descendants
    );
}

/// `add_streaming` は `Copied` / `Converted` の配下だけを `descendant_items` へ写す（#2531）。
/// `CopiedPartial` は Move で出所が残るのでタグも動かさない。落ちる条件: 種別を見ずに写す／写さない。
#[test]
fn add_streaming_carries_descendants_only_for_complete_transfers() {
    use super::super::{ItemOutcome, ItemOutcomeKind};
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let one = |src: &str| vec![landing(&format!("{src}/c"), "ID::c", &["Top"])];
    let outcomes = vec![
        ItemOutcome {
            src: PathBuf::from("gdrive://COPIED"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\d\\1"),
            },
            descendants: one("gdrive://COPIED"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://CONVERTED"),
            kind: ItemOutcomeKind::Converted {
                dest: PathBuf::from("C:\\d\\2"),
            },
            descendants: one("gdrive://CONVERTED"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://PARTIAL"),
            kind: ItemOutcomeKind::CopiedPartial {
                dest: PathBuf::from("C:\\d\\3"),
            },
            descendants: one("gdrive://PARTIAL"),
        },
        ItemOutcome {
            src: PathBuf::from("gdrive://EMPTY"),
            kind: ItemOutcomeKind::Copied {
                dest: PathBuf::from("C:\\d\\4"),
            },
            descendants: Vec::new(),
        },
    ];
    let map = super::super::jobs::descendant_items_for_test(&src_fs, &outcomes);
    let mut keys: Vec<_> = map.keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            PathBuf::from("gdrive://CONVERTED"),
            PathBuf::from("gdrive://COPIED")
        ]
    );
    assert_eq!(
        map[&PathBuf::from("gdrive://COPIED")],
        one("gdrive://COPIED")
    );
    assert_eq!(
        map[&PathBuf::from("gdrive://CONVERTED")],
        one("gdrive://CONVERTED")
    );
}

/// `mark_sources_retained` は、渡した出所だけを集合に入れ、ジョブ全体の印を立てる（#2543）。
/// 落ちる条件: 渡していない項目まで入れる／`descendant_items` に無い出所を落とす（頂点に配下が
/// 無い項目の出所も残りうる）／印を立てない／空を渡したのに印を立てる。
#[test]
fn mark_sources_retained_flags_only_the_given_tops() {
    use super::super::{ItemOutcome, ItemOutcomeKind};
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let outcome = |src: &str| ItemOutcome {
        src: PathBuf::from(src),
        kind: ItemOutcomeKind::Copied {
            dest: PathBuf::from("C:\\d\\x"),
        },
        descendants: vec![landing(&format!("{src}/c"), "ID::c", &["Top"])],
    };
    let outcomes = vec![outcome("gdrive://A"), outcome("gdrive://B")];
    let (set, flag) = super::super::jobs::retained_after_marking_for_test(
        &src_fs,
        &outcomes,
        &[PathBuf::from("gdrive://B"), PathBuf::from("gdrive://NONE")],
    );
    assert_eq!(
        set.iter()
            .map(|(_, p)| p.clone())
            .collect::<std::collections::HashSet<_>>(),
        std::collections::HashSet::from([
            PathBuf::from("gdrive://B"),
            PathBuf::from("gdrive://NONE")
        ])
    );
    assert!(
        set.iter().all(|(fs, _)| {
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), src_fs.as_ref())
        }),
        "鍵には出所 FS が付く"
    );
    assert!(flag);

    // 何も渡さなければ、集合は空でジョブ全体の印も立たない。
    let (set, flag) = super::super::jobs::retained_after_marking_for_test(&src_fs, &outcomes, &[]);
    assert!(set.is_empty());
    assert!(!flag);
}

// ─── 境界パスの区間が同一性の宛先（MEGA 相当、#2763）──────────────────

/// MEGA 相当の宛先: 書き込み前に実体を作らず（`requires_create_before_write = false`）、
/// `create_dir` はハンドル（`H::{name}`）を返し、書いたファイルの着地は `landed_identity` で
/// `{書き込み先}#landed` へ引き直す。`fail_dir` の名前のフォルダーは作れない。
struct HandleMockFs {
    inner: Arc<MockFileSystem>,
    fail_dir: Option<&'static str>,
}

impl FileSystem for HandleMockFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for HandleMockFs {
    fn create_dir_impl(
        &self,
        path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if self.fail_dir == Some(name) {
            return Err(AppError::Unsupported);
        }
        let _ = self.inner.create_dir(path, name, owner);
        Ok(PathBuf::from(format!("H::{name}")))
    }
    fn reports_landed_identity(&self) -> bool {
        true
    }
    fn landed_identity(&self, written: &Path) -> Option<PathBuf> {
        Some(PathBuf::from(format!("{}#landed", written.display())))
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }

    // ─── 以降はテストで未使用。内部モックへ委譲する ───
    fn create_file(
        &self,
        dir: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(dir, name, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.inner
            .delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.copy_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn move_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut crate::domain::job_ui::ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.inner.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
}

fn handle_dest(fail_dir: Option<&'static str>) -> Arc<dyn FileSystem> {
    Arc::new(HandleMockFs {
        inner: Arc::new(MockFileSystem::new(vec![])),
        fail_dir,
    })
}

/// 書いたファイルの着地を `landed_identity` で引き直す。
fn landed(dir: &str, name: &str) -> String {
    let written = crate::domain::fs_boundary_path::join_child(Path::new(dir), name);
    format!("{}#landed", written.display())
}

/// 同一性の宛先へフォルダーを運ぶと、頂点は `create_dir` の戻り値、配下はフォルダーなら
/// `create_dir` の戻り値・ファイルなら `landed_identity` で引き直した着地で実績に載る（#2763）。
/// 落ちる条件: 配下を記録しない（パス型と同じ扱い）／ファイルの着地に合成パスを入れる。
#[test]
fn cross_fs_copy_into_a_handle_fs_records_landed_identities() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());

    let outcomes = copy_descendants_tree(src_fs, handle_dest(None));
    assert_eq!(outcomes.len(), 1);
    assert!(
        matches!(
            &outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { dest } if dest == Path::new("H::Top")
        ),
        "{:?}",
        outcomes[0].kind
    );
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing("C:\\src\\Top\\S", "H::S", &["Top"]),
            landing("C:\\src\\Top\\a.txt", &landed("H::Top", "a.txt"), &["Top"]),
            landing(
                "C:\\src\\Top\\S\\b.txt",
                &landed("H::S", "b.txt"),
                &["Top", "S"]
            ),
        ])
    );
}

/// トップレベルのファイルも着地を引き直す（#2763）。落ちる条件: 実績が合成パスのまま。
#[test]
fn cross_fs_copy_of_a_file_into_a_handle_fs_reports_the_landed_identity() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top\\a.txt")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        handle_dest(None),
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(
            &outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { dest }
                if dest.as_path() == Path::new(&landed("ROOT", "a.txt"))
        ),
        "{:?}",
        outcomes[0].kind
    );
}

/// 同一性の宛先では `create_dir` の失敗を伝播する（#2763）。合成パスの親は子の書き込みで解けず、
/// 中身の無いフォルダーなら作れていないのに `Copied` になる。
/// 落ちる条件: パス型と同じく失敗を無視して合成パスで続ける。
#[test]
fn cross_fs_copy_into_a_handle_fs_propagates_a_create_dir_failure() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(descendants_source_tree());
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\Top")],
        None,
        None,
        src_fs,
        PathBuf::from("ROOT"),
        handle_dest(Some("S")),
        &no_op_progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(matches!(result, Err(AppError::Unsupported)), "{result:?}");
    assert!(
        !matches!(
            outcomes[0].kind,
            super::super::ItemOutcomeKind::Copied { .. }
        ),
        "{:?}",
        outcomes[0].kind
    );
}

/// 出所が同一性の FS（MEGA 相当）でも配下を記録する（#2764）。出所の子のキーの区間はハンドルで、
/// 宛先の名前の区間へ接頭辞では差し替えられない——タグ追従は控えた着地から子ごとに組む。
/// 落ちる条件: 出所側は `requires_create_before_write` だけを見て配下を記録しない。
#[test]
fn cross_fs_copy_from_a_handle_fs_records_descendants() {
    let src_fs: Arc<dyn FileSystem> = Arc::new(HandleMockFs {
        inner: Arc::new(descendants_source_tree()),
        fail_dir: None,
    });
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let outcomes = copy_descendants_tree(src_fs, dest_fs);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        sorted_by_src(outcomes[0].descendants.clone()),
        sorted_by_src(vec![
            landing(r"C:\src\Top\S", r"ROOT\Top\S", &["Top"]),
            landing(r"C:\src\Top\a.txt", r"ROOT\Top\a.txt", &["Top"]),
            landing(r"C:\src\Top\S\b.txt", r"ROOT\Top\S\b.txt", &["Top", "S"]),
        ])
    );
}
