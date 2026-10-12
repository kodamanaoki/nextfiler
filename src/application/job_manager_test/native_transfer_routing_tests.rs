//! ネイティブ転送 / ストリーミングの振り分けテスト（Issue #456）。
//!
//! `CopyJob` は「同一インスタンス かつ `supports_native_transfer()`」のときだけ
//! ネイティブ `copy_items` を使い、それ以外は `cross_fs_copy_items`（ストリーミング）
//! にフォールバックする。ここでは同一インスタンスでも `supports_native_transfer()`
//! が false ならストリーミングへ流れること（および既定 true ならネイティブ維持＝回帰なし）
//! を、`MockFileSystem` の呼び出しログで検証する。

use super::super::{CopyJob, FileJob, JobContext};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, TransferDest, TransferSource, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockDelegatingFs, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

/// `MockFileSystem` に全て委譲しつつ `supports_native_transfer()` だけ false に上書きする FS。
struct NoNativeFs(MockFileSystem);

impl FileSystem for NoNativeFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(path)
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for NoNativeFs {
    fn supports_native_transfer(&self) -> bool {
        false
    }
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.0.create_file(parent_path, base_name, owner)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.0.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        self.0.delete_items(paths, names, owner, progress, cancel)
    }
    fn copy_items(
        &self,
        srcs: &[PathBuf],
        names: Option<&[String]>,
        dest_names: Option<&[Option<String>]>,
        dest: &Path,
        owner: Option<isize>,
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.0.copy_items(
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
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        self.0.move_items(
            srcs, names, dest_names, dest, owner, conflict, progress, cancel,
        )
    }
    fn duplicate_item(
        &self,
        src: &Path,
        dest_dir: &Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.0
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &Path,
        created: Option<SystemTime>,
        modified: Option<SystemTime>,
        accessed: Option<SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.0
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.0.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.0
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

/// `CopyJob` を 1 件ぶん組み立てて実行する。
fn run_copy(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    src: PathBuf,
    dest_dir: PathBuf,
) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: TransferSource::all_from(vec![src], Vec::new(), &src_fs),
        dest: dest_dir,
        dest_fs,
        hwnd: None,
        verify: false,
    };
    job.execute(&ctx)
}

#[test]
fn same_instance_without_native_transfer_uses_streaming() {
    let inner = MockFileSystem::new(vec![]);
    let src = PathBuf::from("C:\\src\\hello.txt");
    inner.set_read_data(src.clone(), b"hello".to_vec());

    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(NoNativeFs(inner));

    // src も dest も同一インスタンスだが supports_native_transfer() == false。
    let res = run_copy(fs.clone(), fs.clone(), src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "streaming copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "ストリーミング経路なら open_write が呼ばれるはず: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "ネイティブ copy_items は呼ばれないはず: {:?}",
        *log
    );
}

/// 検索結果（`search://`）を出所とする転送も、基底が宛先と同じならネイティブ転送へ流す（#1763）。
///
/// ペインが持つ `SearchFileSystem` は基底 FS へ能力を委譲するラッパーで、実際に `copy_items` を
/// 実行するのは基底そのもの。にもかかわらずラッパーの番地で同一性を答えていたため、
/// **ローカル→ローカルでもストリーミング経路**を通っていた。その結果、
/// `docs/dev/specs/operations/commands.md` が規定する「OS のシェル転送で完結する場合は
/// Windows 標準の競合ダイアログ」ではなくアプリ自前の上書き確認が出る、という食い違いになる。
#[test]
fn a_search_sourced_transfer_onto_its_own_base_uses_native() {
    let inner = MockFileSystem::new(vec![]);
    let calls = inner.calls.clone();
    let base: Arc<dyn FileSystem> = Arc::new(inner);
    let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(base.clone()));

    let src = PathBuf::from("C:\\src\\hello.txt");
    let res = run_copy(search, base, src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "native copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "検索の基底が宛先と同一なら copy_items が呼ばれるはず: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "ネイティブ経路では open_write は呼ばれないはず: {:?}",
        *log
    );
}

/// 剥がすのは委譲の層だけ——**基底が違えば従来どおりストリーミング**（#1763）。
///
/// ごみ箱基点・クラウド基点の検索から別 FS へ運ぶ場合がこれに当たる。ここが緩むと、
/// 別アカウント間でサーバーサイド copy を試みる（`is_same_filesystem` が防いでいる事故）。
#[test]
fn a_search_over_another_base_still_streams() {
    let src_inner = MockFileSystem::new(vec![]);
    let src = PathBuf::from("C:\\src\\hello.txt");
    src_inner.set_read_data(src.clone(), b"hello".to_vec());
    let src_calls = src_inner.calls.clone();
    let other_base: Arc<dyn FileSystem> = Arc::new(src_inner);
    let search: Arc<dyn FileSystem> = Arc::new(MockDelegatingFs::new(other_base));

    let dest_inner = MockFileSystem::new(vec![]);
    let dest_calls = dest_inner.calls.clone();
    let dest: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let res = run_copy(search, dest, src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "streaming copy failed: {:?}", res);

    assert!(
        dest_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "基底が違えばストリーミング経路のはず: {:?}",
        *dest_calls.lock().unwrap()
    );
    assert!(
        !src_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "ネイティブ copy_items は呼ばれないはず: {:?}",
        *src_calls.lock().unwrap()
    );
}

/// `WritableFileSystem::remove_empty_dir` の既定実装（#2029）は override しない限り
/// 「持たない」＝`Ok(Unsupported)` を返す。`NoNativeFs` はこのメソッドを override しない
/// FS の一例として使う。
///
/// 落ちる条件: 既定が `Err` を返す（対応していないだけなのに失敗として扱われる）／
/// `Ok(Removed)` を返す（何もしていないのに「消した」と名乗る）。
#[test]
fn the_default_remove_empty_dir_does_nothing() {
    let fs = NoNativeFs(MockFileSystem::new(vec![]));
    let result = fs.remove_empty_dir(Path::new("C:\\proj\\img"));
    assert_eq!(
        result.expect("既定実装は Err を返さない"),
        crate::domain::file_system::EmptyDirRemoval::Unsupported
    );
}

#[test]
fn same_instance_with_native_transfer_uses_native() {
    // 既定（supports_native_transfer() == true）の同一インスタンスはネイティブ転送を維持する（回帰防止）。
    let inner = MockFileSystem::new(vec![]);
    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let src = PathBuf::from("C:\\src\\hello.txt");
    let res = run_copy(fs.clone(), fs.clone(), src, PathBuf::from("C:\\dest"));
    assert!(res.is_ok(), "native copy failed: {:?}", res);

    let log = calls.lock().unwrap();
    assert!(
        log.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "同一インスタンス＋ネイティブ対応なら copy_items が呼ばれるはず: {:?}",
        *log
    );
    assert!(
        !log.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "ネイティブ経路では open_write は呼ばれないはず: {:?}",
        *log
    );
}
