//! 同一インスタンスの転送で出所を先に読み切る（#2796）のテスト。
//!
//! WPD は同じ端末でダウンロードのストリームが開いていると `begin_upload`・上書きの退避改名を
//! `ERROR_BUSY` で拒む。`SpoolFs` は「出所の reader が生きている間は `open_write` / `rename` を
//! 拒む」端末を `MockFileSystem` の上に再現する（生存数は reader の `Drop` で減る）。

use super::super::{CopyJob, FileJob, JobContext, MoveJob, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, TransferDest, TransferSource, TrashedItem,
    WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// 生存数を数える reader。最初の `read` でキャンセルを立てる設定もできる。
struct CountedReader {
    inner: Cursor<Vec<u8>>,
    alive: Arc<AtomicUsize>,
    cancel_on_read: Option<Arc<AtomicBool>>,
}

impl Read for CountedReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(flag) = &self.cancel_on_read {
            flag.store(true, Ordering::SeqCst);
        }
        self.inner.read(buf)
    }
}

impl Drop for CountedReader {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `MockFileSystem` に委譲し、端末の「読み取りが開いている間は書けない」制約を足す FS。
struct SpoolFs {
    inner: MockFileSystem,
    needs_closed: bool,
    /// 端末が数える reader の生存数。別インスタンスどうしでも同じ値を渡して共有できる。
    alive: Arc<AtomicUsize>,
    /// 真なら、reader が生きている間の `open_write` / `rename` を BUSY 相当で拒む。
    busy_while_reading: bool,
    /// `open_write` の時点の reader 生存数。
    alive_at_open_write: Arc<Mutex<Vec<usize>>>,
    cancel_on_read: Option<Arc<AtomicBool>>,
    /// `open_write` に渡されたサイズヒント。
    size_hints: Arc<Mutex<Vec<Option<u64>>>>,
    /// 真なら `get_item` の大きさを 0 と答える（`WPD_OBJECT_SIZE` を返さない端末）。
    lists_zero_size: bool,
    /// 真なら `canonicalize_path` の 1 回目だけ別の場所へ解決する（片側だけ別の値になる FS）。
    first_canonicalize_elsewhere: bool,
    canonicalize_calls: AtomicUsize,
}

impl SpoolFs {
    fn new(inner: MockFileSystem, needs_closed: bool, alive: Arc<AtomicUsize>) -> Self {
        Self {
            inner,
            needs_closed,
            alive,
            busy_while_reading: true,
            alive_at_open_write: Arc::new(Mutex::new(Vec::new())),
            cancel_on_read: None,
            size_hints: Arc::new(Mutex::new(Vec::new())),
            lists_zero_size: false,
            first_canonicalize_elsewhere: false,
            canonicalize_calls: AtomicUsize::new(0),
        }
    }

    fn busy_error() -> AppError {
        AppError::Io(std::io::Error::other("ERROR_BUSY (mock)"))
    }
}

impl FileSystem for SpoolFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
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
        let mut item = self.inner.get_item(path)?;
        if self.lists_zero_size {
            item.size = 0;
        }
        Ok(item)
    }
    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        let n = self.canonicalize_calls.fetch_add(1, Ordering::SeqCst);
        if self.first_canonicalize_elsewhere && n == 0 {
            return PathBuf::from("/elsewhere").join(path.file_name().unwrap_or_default());
        }
        path.to_path_buf()
    }
    fn open_read(&self, path: &Path) -> Result<Box<dyn Read + Send>, AppError> {
        let mut raw = self.inner.open_read(path)?;
        let mut data = Vec::new();
        raw.read_to_end(&mut data).map_err(AppError::Io)?;
        self.alive.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(CountedReader {
            inner: Cursor::new(data),
            alive: self.alive.clone(),
            cancel_on_read: self.cancel_on_read.clone(),
        }))
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for SpoolFs {
    fn supports_native_transfer(&self) -> bool {
        false
    }
    fn needs_source_closed_before_write(&self) -> bool {
        self.needs_closed
    }
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if self.busy_while_reading && self.alive.load(Ordering::SeqCst) > 0 {
            return Err(Self::busy_error());
        }
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        if self.busy_while_reading && self.alive.load(Ordering::SeqCst) > 0 {
            return Err(Self::busy_error());
        }
        self.inner.rename(target, new_name, owner)
    }
    fn delete_items(
        &self,
        paths: &[PathBuf],
        names: Option<&[String]>,
        owner: Option<isize>,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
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
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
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
        conflict: &mut ConflictResolver,
        progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        cancel: Option<&AtomicBool>,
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
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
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
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        let alive = self.alive.load(Ordering::SeqCst);
        self.alive_at_open_write.lock().unwrap().push(alive);
        self.size_hints.lock().unwrap().push(size_hint);
        if self.busy_while_reading && alive > 0 {
            return Err(Self::busy_error());
        }
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

const SRC: &str = "C:\\src\\hello.txt";
const SRC_DIR: &str = "C:\\src";
const DEST_DIR: &str = "C:\\dest";
const DEST_FILE: &str = "C:\\dest\\hello.txt";

fn payload() -> Vec<u8> {
    (0..20_000u32).map(|i| (i % 251) as u8).collect()
}

/// 出所に `payload()` を持つ内側のモック（宛先に同名を置くなら `dest_exists`）。
fn inner_with_source(dest_exists: bool) -> MockFileSystem {
    let inner = MockFileSystem::new(if dest_exists { vec![DEST_FILE] } else { vec![] });
    inner.set_read_data(PathBuf::from(SRC), payload());
    inner
}

fn written_values(
    written: &Arc<Mutex<std::collections::HashMap<PathBuf, Vec<u8>>>>,
) -> Vec<Vec<u8>> {
    written.lock().unwrap().values().cloned().collect()
}

fn job_ctx<'a>(
    progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),
    cancel: &'a AtomicBool,
    ui: &'a FixedChoiceDelegate,
) -> JobContext<'a> {
    JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: cancel,
        ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    }
}

fn run_copy_job(src_fs: Arc<dyn FileSystem>, dest_fs: Arc<dyn FileSystem>) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = job_ctx(&progress, &cancel, &ui);
    CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: TransferSource::all_from(vec![PathBuf::from(SRC)], Vec::new(), &src_fs),
        dest: PathBuf::from(DEST_DIR),
        dest_fs,
        hwnd: None,
        verify: false,
    }
    .execute(&ctx)
}

fn run_move_job(src_fs: Arc<dyn FileSystem>, dest_fs: Arc<dyn FileSystem>) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = job_ctx(&progress, &cancel, &ui);
    MoveJob {
        items: TransferSource::all_from(vec![PathBuf::from(SRC)], Vec::new(), &src_fs),
        dest: PathBuf::from(DEST_DIR),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
    .execute(&ctx)
}

/// 同じ FS の中で `SRC` を `dest` へコピー（`is_move` なら移動）するジョブを流す。
fn run_job_into(fs: Arc<dyn FileSystem>, dest: &str, is_move: bool) -> Result<(), AppError> {
    run_job_from(fs, SRC, dest, is_move)
}

/// 同じ FS の中で `src` を `dest` へコピー（`is_move` なら移動）するジョブを流す。衝突には
/// 常に［上書き］で答える。
fn run_job_from(
    fs: Arc<dyn FileSystem>,
    src: &str,
    dest: &str,
    is_move: bool,
) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = job_ctx(&progress, &cancel, &ui);
    let items = TransferSource::all_from(vec![PathBuf::from(src)], Vec::new(), &fs);
    if is_move {
        MoveJob {
            items,
            dest: PathBuf::from(dest),
            dest_fs: fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            verify: false,
        }
        .execute(&ctx)
    } else {
        CopyJob {
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: None,
            timestamp_tolerance: Default::default(),
            items,
            dest: PathBuf::from(dest),
            dest_fs: fs,
            hwnd: None,
            verify: false,
        }
        .execute(&ctx)
    }
}

/// `cross_fs_copy_items` を直接呼ぶ（進捗・キャンセルを観測したいテスト用）。
fn run_cross(
    src_fs: Arc<dyn FileSystem>,
    dest_fs: Arc<dyn FileSystem>,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancel: Option<&AtomicBool>,
) -> Result<(), AppError> {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from(SRC)],
        None,
        None,
        src_fs,
        PathBuf::from(DEST_DIR),
        dest_fs,
        progress,
        cancel,
        &mut conflict,
        false,
        None,
        None,
    );
    result
}

/// 同一インスタンス＋フラグ真なら、コピーも移動も書き込みの前に出所が閉じている。
/// 落ちる条件: 出所を読み切らずに流す（`open_write` の時点で reader が生きていて BUSY になる）。
#[test]
fn same_instance_closes_source_before_write() {
    for is_move in [false, true] {
        let inner = inner_with_source(false);
        let written = inner.write_data.clone();
        let alive = Arc::new(AtomicUsize::new(0));
        let fs = Arc::new(SpoolFs::new(inner, true, alive.clone()));
        let at_open = fs.alive_at_open_write.clone();
        let dyn_fs: Arc<dyn FileSystem> = fs;

        let res = if is_move {
            run_move_job(dyn_fs.clone(), dyn_fs.clone())
        } else {
            run_copy_job(dyn_fs.clone(), dyn_fs.clone())
        };
        assert!(res.is_ok(), "is_move={is_move}: {res:?}");
        assert_eq!(*at_open.lock().unwrap(), vec![0], "is_move={is_move}");
        assert!(
            written_values(&written).contains(&payload()),
            "宛先の中身が出所と一致する (is_move={is_move})"
        );
        assert_eq!(alive.load(Ordering::SeqCst), 0);
    }
}

/// 宛先に同名が在る上書きでも成功する。
/// 落ちる条件: 上書きの衝突解決を通った後の `open_write` が reader の生きている間に走る
/// （WPD の退避改名は `open_write` の中なので、ここで順序を守れば読み切った後になる）。
#[test]
fn same_instance_overwrite_closes_source_first() {
    let inner = inner_with_source(true);
    let written = inner.write_data.clone();
    let calls = inner.calls.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let fs: Arc<dyn FileSystem> = Arc::new(SpoolFs::new(inner, true, alive));

    let res = run_copy_job(fs.clone(), fs.clone());
    assert!(res.is_ok(), "{res:?}");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "上書きでも open_write まで進む"
    );
    assert!(written_values(&written).contains(&payload()));
}

/// フラグ真でも出所と宛先が別インスタンスなら読み切らない（ストリーミングのまま）。
/// 落ちる条件: `is_same_filesystem` を見ずにフラグだけで読み切る（`open_write` 時点の生存数が 0 になる）。
#[test]
fn different_instances_keep_streaming() {
    let alive = Arc::new(AtomicUsize::new(0));
    let src = SpoolFs::new(inner_with_source(false), true, alive.clone());
    let mut dest = SpoolFs::new(MockFileSystem::new(vec![]), true, alive.clone());
    dest.busy_while_reading = false;
    let at_open = dest.alive_at_open_write.clone();
    let written = dest.inner.write_data.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest);

    let res = run_copy_job(src_fs, dest_fs);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(*at_open.lock().unwrap(), vec![1]);
    assert!(written_values(&written).contains(&payload()));
}

/// 同一インスタンスでもフラグ偽なら従来どおりストリーミング。
/// 落ちる条件: フラグを見ずに同一インスタンスなら常に読み切る。
#[test]
fn flag_off_keeps_streaming() {
    let inner = inner_with_source(false);
    let written = inner.write_data.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = SpoolFs::new(inner, false, alive);
    fs.busy_while_reading = false;
    let at_open = fs.alive_at_open_write.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    let res = run_copy_job(dyn_fs.clone(), dyn_fs.clone());
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(*at_open.lock().unwrap(), vec![1]);
    assert!(written_values(&written).contains(&payload()));
}

/// 読み切りの途中でキャンセルが立つと、宛先は何も開かれない。
/// 落ちる条件: 読み切り中にキャンセルを見ない／キャンセル後に `open_write` / `create_file` へ進む。
#[test]
fn cancel_while_spooling_writes_nothing() {
    let cancel = Arc::new(AtomicBool::new(false));
    let inner = inner_with_source(false);
    let calls = inner.calls.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = SpoolFs::new(inner, true, alive.clone());
    fs.cancel_on_read = Some(cancel.clone());
    let at_open = fs.alive_at_open_write.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    // 最初の `read` でキャンセルが立つ。読み切りは次のチャンクの前に気付いて止まる。
    let res = run_cross(dyn_fs.clone(), dyn_fs, &|_| {}, Some(&*cancel));
    assert!(matches!(res, Err(AppError::OperationCancelled)), "{res:?}");
    assert!(
        at_open.lock().unwrap().is_empty(),
        "open_write は呼ばれない"
    );
    assert!(
        !calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "{:?}",
        calls.lock().unwrap()
    );
    assert_eq!(alive.load(Ordering::SeqCst), 0, "reader は閉じられる");
}

/// 読み切ったときの進捗は 1 本のバーで単調に進み、最後は 2×size で満ちる。
/// 落ちる条件: 書き込みの進捗にオフセットが載らず 0 へ戻る／分母が実長の 2 倍にならない。
#[test]
fn spool_progress_is_monotonic() {
    let inner = inner_with_source(false);
    let alive = Arc::new(AtomicUsize::new(0));
    let fs: Arc<dyn FileSystem> = Arc::new(SpoolFs::new(inner, true, alive));
    let log: Arc<Mutex<Vec<ProgressInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    let callback = move |info: ProgressInfo| sink.lock().unwrap().push(info);

    let res = run_cross(fs.clone(), fs, &callback, None);
    assert!(res.is_ok(), "{res:?}");

    let size = payload().len() as u64;
    let log = log.lock().unwrap();
    assert!(
        log.windows(2)
            .all(|w| w[0].processed_bytes <= w[1].processed_bytes),
        "processed_bytes は減らない: {:?}",
        log.iter().map(|i| i.processed_bytes).collect::<Vec<_>>()
    );
    let last = log.last().expect("進捗が出る");
    assert_eq!(last.total_bytes, 2 * size);
    assert_eq!(last.processed_bytes, last.total_bytes);
    assert!(
        log.iter().any(|i| i.processed_bytes == size),
        "読み切り完了の境目（len）を通る"
    );
}

/// 読み切った項目は、一覧の大きさでなく読み切った実長をサイズヒントに申告する。
/// 落ちる条件: ヒントを `item.size`（ここでは 0）や進捗の分母（実長の 2 倍）に戻す——WPD は
/// 申告長と食い違う書き込みを確定しない。
#[test]
fn spooled_write_declares_the_read_length() {
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = SpoolFs::new(inner_with_source(false), true, alive);
    fs.lists_zero_size = true;
    let hints = fs.size_hints.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    let res = run_copy_job(dyn_fs.clone(), dyn_fs);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(*hints.lock().unwrap(), vec![Some(payload().len() as u64)]);
}

/// 削除の呼び出しがあったか。
fn deleted_anything(calls: &Arc<Mutex<Vec<CallLog>>>) -> bool {
    calls.lock().unwrap().iter().any(|c| {
        matches!(
            c,
            CallLog::DeleteItems(..)
                | CallLog::DeleteItemsPermanently(..)
                | CallLog::DeletePermanentlyWithoutElevation(..)
        )
    })
}

/// 同一インスタンスで読みながら書く FS（SFTP / FTP の形。#2801）。読み取り中の書き込みを拒まない。
fn streaming_fs(inner: MockFileSystem) -> SpoolFs {
    let mut fs = SpoolFs::new(inner, false, Arc::new(AtomicUsize::new(0)));
    fs.busy_while_reading = false;
    fs
}

/// 既存が出所そのもの（同じフォルダーへ戻す）なら、上書きを選んでいても書かず、移動も出所を
/// 消さない。読み切る FS（WPD。#2796）だけでなく、読みながら書く FS（SFTP / FTP。#2801）でも。
/// 落ちる条件: 自分自身へ上書きする（`open_write` が呼ばれる。SFTP ではここで出所が切り詰まる）／
/// 移動がその後に出所を消して唯一の実体を失う。
#[test]
fn same_instance_skips_overwriting_the_source_itself() {
    for needs_closed in [true, false] {
        for is_move in [false, true] {
            let inner = MockFileSystem::new(vec![SRC]);
            inner.set_read_data(PathBuf::from(SRC), payload());
            let calls = inner.calls.clone();
            let fs = if needs_closed {
                Arc::new(SpoolFs::new(inner, true, Arc::new(AtomicUsize::new(0))))
            } else {
                Arc::new(streaming_fs(inner))
            };
            let at_open = fs.alive_at_open_write.clone();
            let dyn_fs: Arc<dyn FileSystem> = fs;

            let res = run_job_into(dyn_fs.clone(), SRC_DIR, is_move);
            let case = format!("needs_closed={needs_closed} is_move={is_move}");
            assert!(res.is_ok(), "{case}: {res:?}");
            assert!(
                at_open.lock().unwrap().is_empty(),
                "自分自身へ書かない ({case})"
            );
            assert!(dyn_fs.exists(Path::new(SRC)), "出所が残る ({case})");
            assert!(!deleted_anything(&calls), "出所を消さない ({case})");
        }
    }
}

/// 同じ物理書庫を**別インスタンス**で開いた組（2 つのペインで同じ書庫を開いた形）でも、衝突の相手が
/// 出所自身なら上書きしない。インスタンスは別なのでネイティブ転送には乗らず、ストリーミングへ来る。
/// 落ちる条件: 出所自身の判定がインスタンス同一性（`is_same_filesystem`）だけを見て、同じ保存先
/// （`is_same_store`）を見ない（宛先の `open_write` が呼ばれる）。
#[test]
fn same_backing_store_in_another_instance_skips_the_source_itself() {
    use crate::tests::mocks::MockBackedFs;
    const ARCHIVE: &str = "C:\\work\\a.zip";
    let src_base = MockFileSystem::new(vec![SRC]);
    src_base.set_read_data(PathBuf::from(SRC), payload());
    // 宛先のインスタンスからも同じエントリが見える。
    let dest_base = MockFileSystem::new(vec![SRC]);
    let dest_calls = dest_base.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(MockBackedFs::with_base(ARCHIVE, src_base));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockBackedFs::with_base(ARCHIVE, dest_base));

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let progress = |_: ProgressInfo| {};
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from(SRC)],
        None,
        None,
        src_fs,
        PathBuf::from(SRC_DIR),
        dest_fs,
        &progress,
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(
        matches!(
            outcomes[0].kind,
            crate::application::job_manager::ItemOutcomeKind::Skipped
        ),
        "{:?}",
        outcomes[0].kind
    );
    assert!(
        !dest_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "同じ書庫のエントリ自身へ書かない"
    );
}

/// 読みながら書く FS でも、衝突の相手が出所と**別の実体**なら従来どおり上書きし、移動は出所を消す。
/// 落ちる条件: 出所自身かの判定が広すぎて（同じインスタンスというだけで）別の実体への上書きまで
/// 飛ばす。
#[test]
fn same_instance_streaming_still_overwrites_a_different_file() {
    for is_move in [false, true] {
        let inner = inner_with_source(true);
        let written = inner.write_data.clone();
        let calls = inner.calls.clone();
        let fs: Arc<dyn FileSystem> = Arc::new(streaming_fs(inner));

        let res = run_job_from(fs, SRC, DEST_DIR, is_move);
        assert!(res.is_ok(), "is_move={is_move}: {res:?}");
        assert_eq!(
            written.lock().unwrap().get(Path::new(DEST_FILE)),
            Some(&payload()),
            "宛先の既存を出所の中身で上書きする (is_move={is_move})"
        );
        assert_eq!(
            deleted_anything(&calls),
            is_move,
            "移動だけが出所を消す (is_move={is_move})"
        );
    }
}

/// フォルダーを自分の親へ運ぶ（宛先の同名フォルダーが自分自身。結合の中で子が自分自身と衝突する）
/// とき、子を自分自身へ上書きせず、移動もフォルダーを消さない。
/// 落ちる条件: 結合の中の子を自分自身へ上書きする（SFTP では中身が空になる）／子を飛ばしたのに
/// フォルダーを運びきった扱いにして、移動が出所フォルダーごと消す。
#[test]
fn same_instance_folder_into_its_own_parent_keeps_children() {
    for is_move in [false, true] {
        let inner = MockFileSystem::new(vec![SRC_DIR, SRC]);
        inner.mark_as_dir(PathBuf::from(SRC_DIR));
        inner.set_read_data(PathBuf::from(SRC), payload());
        inner.set_directory_listing(
            PathBuf::from(SRC_DIR),
            vec![FileItem::new(
                "hello.txt".to_string(),
                PathBuf::from(SRC),
                crate::domain::file_system::FileType::File,
                payload().len() as u64,
                None,
                0x20,
            )],
        );
        let calls = inner.calls.clone();
        let fs = Arc::new(streaming_fs(inner));
        let at_open = fs.alive_at_open_write.clone();
        let dyn_fs: Arc<dyn FileSystem> = fs;

        let res = run_job_from(dyn_fs.clone(), SRC_DIR, "C:\\", is_move);
        assert!(res.is_ok(), "is_move={is_move}: {res:?}");
        assert!(
            at_open.lock().unwrap().is_empty(),
            "子を自分自身へ書かない (is_move={is_move})"
        );
        assert!(
            dyn_fs.exists(Path::new(SRC)),
            "子が残る (is_move={is_move})"
        );
        assert!(
            !deleted_anything(&calls),
            "出所フォルダーを消さない (is_move={is_move})"
        );
    }
}

/// 生のパスが一致する衝突は、`canonicalize_path` が片側だけ別の値に解決しても（通信の失敗で片側だけ
/// 入力のままに畳まれた形）出所自身として飛ばす。
/// 落ちる条件: 生パスの短絡が無く、片側だけの解決で不一致になって上書きに進む（`open_write` が呼ばれる）。
#[test]
fn same_path_skips_even_when_only_one_side_resolves() {
    let inner = MockFileSystem::new(vec![SRC]);
    inner.set_read_data(PathBuf::from(SRC), payload());
    let calls = inner.calls.clone();
    let mut fs = streaming_fs(inner);
    fs.first_canonicalize_elsewhere = true;
    let at_open = fs.alive_at_open_write.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    let res = run_job_into(dyn_fs.clone(), SRC_DIR, false);
    assert!(res.is_ok(), "{res:?}");
    assert!(at_open.lock().unwrap().is_empty(), "自分自身へ書かない");
    assert!(dyn_fs.exists(Path::new(SRC)), "出所が残る");
    assert!(!deleted_anything(&calls), "出所を消さない");
}
