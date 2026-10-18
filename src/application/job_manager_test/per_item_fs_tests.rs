//! per-item FS 化（Issue #457）の検証。
//!
//! `CopyJob` / `MoveJob` は `items: Vec<(PathBuf, Arc<dyn FileSystem>)>` を受け取り、出所 FS の
//! インスタンス同一性でグループ化して「ネイティブ一括」/「ストリーミング逐次」へ振り分ける。
//! ジョブ単位で 1 つの `ConflictResolver` を共有し、項目単位の結果（`ItemOutcome`）を記録する。

use super::super::{
    CopyJob, DeleteJob, FileJob, ItemOutcome, ItemOutcomeKind, JobContext, MoveJob,
    TransferUndoInfo, cross_fs_copy_items,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    FileItem, FileSystem, FileType, NativeCopyOutcome, ProgressInfo, TransferDest, TransferSource,
    TrashedItem, WritableFileSystem,
};
use crate::domain::job_ui::{ConflictResolver, JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// 呼び出し回数を数え、固定の choice を返すテスト用 delegate。
struct CountingDelegate {
    choice: OverwriteChoice,
    calls: AtomicUsize,
}

impl CountingDelegate {
    fn new(choice: OverwriteChoice) -> Self {
        Self {
            choice,
            calls: AtomicUsize::new(0),
        }
    }
    fn count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl JobUiDelegate for CountingDelegate {
    fn ask_overwrite(
        &self,
        _conflict: &crate::domain::job_ui::ConflictInfo,
        _multiple: bool,
    ) -> OverwriteChoice {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.choice
    }
}

/// `(パス, 表示名, 出所 FS)` のタプル列を転送項目列へ直す（テストの読みやすさ用）。
fn srcs(items: Vec<(PathBuf, String, Arc<dyn FileSystem>)>) -> Vec<TransferSource> {
    items
        .into_iter()
        .map(|(path, name, fs)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path,
            name,
            fs,
            rel_dir: Vec::new(),
        })
        .collect()
}

/// ジョブを 1 件実行する（進捗 no-op・キャンセル無し）。
fn run_job(job: impl FileJob, ui: &dyn JobUiDelegate) -> Result<(), AppError> {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// ジョブを実行し、結果と捕捉した `transfer_undo` の両方を返す（#544 の部分失敗検証用）。
fn run_job_capture(
    job: impl FileJob,
    ui: &dyn JobUiDelegate,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    (res, undo)
}

/// ネイティブ転送が**部分成功したうえで失敗する** FS（#1720 / PR#1729 のレビュー P1）。
///
/// 実物（`LocalFileSystem`）は取りこぼしがあると `Err` を返しつつ転送済みの `TransferDest` を
/// 持ち帰る。ここではその形だけを模す——`copy_items` / `move_items`（実績を捨てる側）は
/// 呼ばれないこと自体が検証対象なので、**呼ばれたら panic させて経路を固定する**。
struct PartialFailureFs {
    inner: MockFileSystem,
    /// 転送できた 1 件（`copy_items_partial` が実績として返す）。
    transferred: TransferDest,
}

impl FileSystem for PartialFailureFs {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for PartialFailureFs {
    fn create_dir_impl(
        &self,
        parent_path: &std::path::Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &std::path::Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(
        &self,
        target: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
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
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("ジョブ層は実績を捨てる copy_items ではなく copy_items_partial を呼ぶこと（#1720）");
    }
    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("ジョブ層は実績を捨てる move_items ではなく move_items_partial を呼ぶこと（#1720）");
    }
    fn copy_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome::from_dests(vec![self.transferred.clone()]),
            Err(AppError::ItemsNotTransferred("dot.".into())),
        )
    }
    fn move_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome::from_dests(vec![self.transferred.clone()]),
            Err(AppError::ItemsNotTransferred("dot.".into())),
        )
    }
    fn duplicate_item(
        &self,
        src: &std::path::Path,
        dest_dir: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &std::path::Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &std::path::Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &std::path::Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
}

/// 部分成功した転送は、**ジョブが失敗しても**実績が `TransferUndoInfo` に載ること
/// （#1720 / PR#1729 のレビュー P1）。
///
/// ここを落とすと `undo_info.items` が空になり、`UndoState::apply_completion` の失敗経路は
/// 「実変更なし」と判定して何も記録しない——直後の `Z` が**一つ前の無関係な操作**を取り消す。
#[test]
fn a_partially_failed_native_transfer_still_records_what_moved() {
    let src = PathBuf::from("C:\\src\\normal.txt");
    let dest_dir = PathBuf::from("C:\\dest");
    let transferred = TransferDest {
        src: src.clone(),
        dest: dest_dir.join("normal.txt"),
        overwrote: false,
    };
    let fs: Arc<dyn FileSystem> = Arc::new(PartialFailureFs {
        inner: MockFileSystem::new(vec![]),
        transferred: transferred.clone(),
    });

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    for is_move in [false, true] {
        let items = srcs(vec![(src.clone(), String::new(), fs.clone())]);
        let (res, undo) = if is_move {
            run_job_capture(
                MoveJob {
                    verify: false,
                    acl: Default::default(),
                    preserve_dir_timestamps: false,
                    unattended: None,
                    timestamp_tolerance: Default::default(),
                    items,
                    dest: dest_dir.clone(),
                    dest_fs: fs.clone(),
                    hwnd: None,
                },
                &ui,
            )
        } else {
            run_job_capture(
                CopyJob {
                    acl: Default::default(),
                    preserve_dir_timestamps: false,
                    unattended: None,
                    timestamp_tolerance: Default::default(),
                    items,
                    dest: dest_dir.clone(),
                    dest_fs: fs.clone(),
                    hwnd: None,
                    verify: false,
                },
                &ui,
            )
        };

        assert!(
            matches!(res, Err(AppError::ItemsNotTransferred(_))),
            "取りこぼしはジョブの失敗として伝わること (is_move={is_move}): {res:?}"
        );
        let undo = undo.expect("失敗でも TransferUndoInfo は書き出されること");
        assert_eq!(
            undo.items,
            vec![(transferred.src.clone(), transferred.dest.clone())],
            "転送できた分が履歴へ載ること (is_move={is_move})"
        );
        assert!(
            !undo.overwrote,
            "上書きしていない実績は可逆なまま (is_move={is_move})"
        );
    }
}

fn delete_call_paths(calls: &[CallLog]) -> Vec<Vec<PathBuf>> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

// -------------------------------------------------------------------------
// グルーピングと振り分け: 同一ジョブ内で「ネイティブ」と「ストリーミング」を併用
// -------------------------------------------------------------------------
#[test]
fn copy_job_groups_by_src_fs_and_dispatches() {
    // fs_a は宛先と同一インスタンス（→ ネイティブ copy_items）。
    // fs_b は別インスタンス（→ ストリーミング: fs_b で open_read、宛先 fs_a で open_write）。
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);

    let fs_b_inner = MockFileSystem::new(vec![]);
    let p_native = PathBuf::from("C:\\a\\native.txt");
    let p_stream = PathBuf::from("C:\\b\\stream.txt");
    fs_b_inner.set_read_data(p_stream.clone(), b"streamed".to_vec());
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let items = srcs(vec![
        (p_native.clone(), String::new(), fs_a.clone()),
        (p_stream.clone(), String::new(), fs_b.clone()),
    ]);
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);

    let a = fs_a_calls.lock().unwrap();
    assert!(
        a.iter()
            .any(|c| matches!(c, CallLog::CopyItems(srcs, _) if srcs == &vec![p_native.clone()])),
        "ネイティブグループは copy_items([native]) を呼ぶべき: {:?}",
        *a
    );
    assert!(
        a.iter().any(|c| matches!(c, CallLog::OpenWrite(..))),
        "ストリーミンググループは宛先 FS で open_write するべき: {:?}",
        *a
    );

    let b = fs_b_calls.lock().unwrap();
    assert!(
        b.iter()
            .any(|c| matches!(c, CallLog::OpenRead(p) if p == &p_stream)),
        "ストリーミンググループは出所 FS で open_read するべき: {:?}",
        *b
    );
    assert!(
        !b.iter().any(|c| matches!(c, CallLog::CopyItems(_, _))),
        "別インスタンスの fs_b でネイティブ copy_items は呼ばれないべき: {:?}",
        *b
    );
}

// -------------------------------------------------------------------------
// 共有 ConflictResolver: 「すべて上書き」が複数グループ・複数 FS を跨いで一貫する
// -------------------------------------------------------------------------
#[test]
fn overwrite_all_is_shared_across_streaming_groups() {
    // 宛先には両ファイルが既存 → どちらも競合する。
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\one.txt", "C:\\dest\\two.txt"]);
    let dest_calls = dest_inner.calls.clone();
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    // p1 と p2 は別々の出所 FS インスタンス → 2 つのストリーミンググループになる。
    let src_b = MockFileSystem::new(vec![]);
    let p1 = PathBuf::from("C:\\b\\one.txt");
    src_b.set_read_data(p1.clone(), b"one".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(src_b);

    let src_c = MockFileSystem::new(vec![]);
    let p2 = PathBuf::from("C:\\c\\two.txt");
    src_c.set_read_data(p2.clone(), b"two".to_vec());
    let fs_c: Arc<dyn FileSystem> = Arc::new(src_c);

    let items = srcs(vec![(p1, String::new(), fs_b), (p2, String::new(), fs_c)]);
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = CountingDelegate::new(OverwriteChoice::OverwriteAll);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);

    assert_eq!(
        ui.count(),
        1,
        "OverwriteAll は最初の 1 回だけ尋ね、グループを跨いで共有されるべき"
    );

    let d = dest_calls.lock().unwrap();
    let writes = d
        .iter()
        .filter(|c| matches!(c, CallLog::OpenWrite(..)))
        .count();
    assert_eq!(
        writes, 2,
        "両ファイルが上書き（書き込み）されるべき: {:?}",
        *d
    );
}

// -------------------------------------------------------------------------
// Move 部分失敗: コピー成功項目のみ削除する
// -------------------------------------------------------------------------
#[test]
fn move_deletes_only_copied_items_on_partial_failure() {
    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let ok_item = PathBuf::from("C:\\src\\ok.txt");
    let bad_item = PathBuf::from("C:\\src\\bad.txt");
    // ok_item は read_data あり → コピー成功。bad_item は read_data 無し → open_read 失敗。
    src_inner.set_read_data(ok_item.clone(), b"ok".to_vec());
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![
        (ok_item.clone(), String::new(), src_fs.clone()),
        (bad_item.clone(), String::new(), src_fs.clone()),
    ]);
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(
        res.is_err(),
        "bad item のコピー失敗で move は Err になるべき"
    );

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![ok_item.clone()]],
        "コピー成功した ok_item のみ削除されるべき: {:?}",
        deletes
    );
    assert!(
        !deletes.iter().any(|d| d.contains(&bad_item)),
        "コピー失敗した bad_item は削除されてはならない: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// Move データ消失防止: 配下ファイルがスキップされた出所ディレクトリは削除しない
// （クロスFS move で未コピー項目を失わないこと。レビュー P1 の回帰テスト）
// -------------------------------------------------------------------------
#[test]
fn move_does_not_delete_directory_when_child_is_skipped() {
    // 宛先に C:\dest\dir\same.txt が既存 → 配下 same.txt が競合する。
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\dir\\same.txt"]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dir = PathBuf::from("C:\\src\\dir");
    let child = PathBuf::from("C:\\src\\dir\\same.txt");
    src_inner.mark_as_dir(dir.clone());
    src_inner.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "same.txt".to_string(),
            child.clone(),
            FileType::File,
            4,
            None,
            0,
        )],
    );
    src_inner.set_read_data(child.clone(), b"data".to_vec());
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![(dir.clone(), String::new(), src_fs.clone())]);
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    // 配下の競合で Skip を選択。
    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "skip は成功扱いになるべき: {:?}", res);

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "配下がスキップされた出所ディレクトリは削除されてはならない: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// Move データ消失防止: 走査が飛ばした reparse point も「未コピー項目」として扱う（#1516）
// -------------------------------------------------------------------------

/// リンクを飛ばした出所ディレクトリも削除しない（#1516）。
///
/// 直前の `move_does_not_delete_directory_when_child_is_skipped` と同じ「運べなかったものが
/// 配下に残るなら出所を消さない」規則を、競合スキップではなく **走査が reparse point を
/// 飛ばした** 場合で固定する。飛ばしたリンクを無視して出所を消すと、リンク先の実体は無傷でも
/// ジャンクションそのものが黙って消える。
///
/// ここで見るのは削除判断の配線だけである。ローカル FS がジャンクションを本当に
/// `FileType::Directory` + 属性ビットで列挙することは、実ジャンクションを作る
/// `cross_fs_reparse_tests` が確かめている。
#[test]
fn move_does_not_delete_directory_when_a_link_is_skipped() {
    /// `FILE_ATTRIBUTE_REPARSE_POINT`。`FileItem::is_reparse_point` と同じく定数値で照合する。
    const REPARSE: u32 = 0x0000_0400;

    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dir = PathBuf::from("C:\\src\\dir");
    let link = PathBuf::from("C:\\src\\dir\\link");
    src_inner.mark_as_dir(dir.clone());
    // リンク自身もディレクトリとして振る舞わせる。こうしないと、ガードが外れたときの失敗が
    // 「リンクをファイルとして読もうとして `open_read` が落ちた」になり、**本当に困ること**
    // ——出所ディレクトリが削除されること——を突けないまま赤くなる。
    src_inner.mark_as_dir(link.clone());
    // ジャンクションは「ディレクトリ + reparse 属性」として列挙される（ローカル FS と同じ形）。
    src_inner.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "link".to_string(),
            link.clone(),
            FileType::Directory,
            0,
            None,
            REPARSE,
        )],
    );
    let src_calls = src_inner.calls.clone();
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let items = srcs(vec![(dir.clone(), String::new(), src_fs.clone())]);
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

    // 競合は起きない（宛先は空）。リンクを飛ばすのは規則であって失敗ではないので Ok になる。
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "リンクを飛ばすのは失敗ではない: {:?}", res);

    let deletes = delete_call_paths(&src_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "リンクを飛ばした出所ディレクトリは削除されてはならない: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// 項目単位の結果記録: cross_fs_copy_items が Copied / Skipped を返す
// -------------------------------------------------------------------------
#[test]
fn cross_fs_records_per_item_outcomes() {
    // 宛先に dup.txt が既存 → 競合（Skip 選択）。fresh.txt は競合なし → コピー。
    let dest_inner = MockFileSystem::new(vec!["C:\\dest\\dup.txt"]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let dup = PathBuf::from("C:\\src\\dup.txt");
    let fresh = PathBuf::from("C:\\src\\fresh.txt");
    src_inner.set_read_data(dup.clone(), b"dup".to_vec());
    src_inner.set_read_data(fresh.clone(), b"fresh".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let ui = FixedChoiceDelegate(OverwriteChoice::Skip);
    let mut conflict = ConflictResolver::new(&ui, true);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        vec![dup.clone(), fresh.clone()],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_ok(), "copy failed: {:?}", result);
    assert_eq!(
        outcomes,
        vec![
            ItemOutcome {
                src: dup,
                kind: ItemOutcomeKind::Skipped,
                descendants: Vec::new(),
            },
            ItemOutcome {
                src: fresh,
                kind: ItemOutcomeKind::Copied {
                    dest: PathBuf::from("C:\\dest\\fresh.txt"),
                },
                descendants: Vec::new(),
            },
        ],
        "項目単位の結果（Skipped / Copied）が順に記録されるべき"
    );
}

// -------------------------------------------------------------------------
// #542 FS 跨ぎ move の Undo 基盤: 完全成功時に transfer_undo へ clean=true と
// 実宛先 (src, dest) が出力され、Undo レコード（Move）を構築できること。
// -------------------------------------------------------------------------
#[test]
fn cross_fs_move_emits_clean_transfer_undo() {
    // dest を別インスタンスにして cross_fs（ストリーミング）経路を通す。
    let dest_inner = MockFileSystem::new(vec![]);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(dest_inner);

    let src_inner = MockFileSystem::new(vec![]);
    let file = PathBuf::from("C:\\src\\doc.txt");
    src_inner.set_read_data(file.clone(), b"payload".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(file.clone(), String::new(), src_fs.clone())]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
    };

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
    let res = job.execute(&ctx);
    assert!(res.is_ok(), "cross-fs move failed: {:?}", res);

    let undo = ctx
        .transfer_undo
        .borrow()
        .clone()
        .expect("move ジョブは transfer_undo を出力すべき");
    assert!(undo.clean, "完全成功した cross-fs move は clean=true");
    assert_eq!(
        undo.items,
        vec![(file.clone(), PathBuf::from("C:\\dest\\doc.txt"))],
        "実宛先 (src, dest) が記録されるべき"
    );
}

// -------------------------------------------------------------------------
// #542 Phase 2: FS 跨ぎ move の Undo（逆転送）の安全性
//
// Undo は逆 move（移動先 → 元の場所への戻し転送）として既存の cross_fs MoveJob を
// 再利用する。順序は「全件戻し転送 → 戻せた（Copied）項目のみ移動先を削除」かつ fail-fast。
// ここでは reverse-source =「移動先」（クラウド相当）、reverse-dest =「元の場所」（ローカル
// 相当）としてモデル化し、戻し転送の成否で移動先が安全に扱われることを検証する。
// -------------------------------------------------------------------------

/// 戻し転送が全件成功すれば、移動先（reverse-source）から削除され元の場所へ復帰する。
#[test]
fn undo_of_cross_fs_move_restores_and_removes_destination() {
    // reverse-dest = 元の場所（ローカル相当）。
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    // reverse-source = 移動先（クラウド相当）。戻すデータを保持する。
    let cloud_inner = MockFileSystem::new(vec![]);
    let moved = PathBuf::from("gdrive://file_a");
    cloud_inner.set_read_data(moved.clone(), b"restore me".to_vec());
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    // 逆 move: items は移動先(cloud)、戻し先 dest は元の親(local)。
    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(moved.clone(), "a.txt".to_string(), cloud_fs.clone())]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_ok(), "戻し転送成功で Undo は ok: {:?}", res);

    // 戻せたので移動先(cloud)から削除されている（順序: 戻し転送成功 → 移動先削除）。
    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![moved.clone()]],
        "戻せた項目のみ移動先から削除されるべき: {:?}",
        deletes
    );
}

/// 戻し転送が失敗したら、移動先（reverse-source）は削除されない（データ保全）。
#[test]
fn undo_of_cross_fs_move_failure_preserves_destination() {
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    // 移動先(cloud)に read_data 無し → 戻し転送（open_read）が失敗する。
    let cloud_inner = MockFileSystem::new(vec![]);
    let moved = PathBuf::from("gdrive://file_a");
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![(moved.clone(), "a.txt".to_string(), cloud_fs.clone())]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_err(), "戻し転送失敗で Undo は Err になるべき");

    // 戻せていないので移動先は削除されず保持される（移動先を消す前に戻し成功を確認）。
    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert!(
        deletes.is_empty(),
        "戻せなかった移動先は削除されてはならない（データ保全）: {:?}",
        deletes
    );
}

/// 部分成功: 戻せた項目のみ移動先から削除し、戻せなかった項目は移動先に保持する。
#[test]
fn undo_of_cross_fs_move_partial_restore_is_safe() {
    let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let cloud_inner = MockFileSystem::new(vec![]);
    let ok = PathBuf::from("gdrive://file_ok");
    let bad = PathBuf::from("gdrive://file_bad");
    // ok は read_data あり → 戻し成功。bad は無し → 戻し失敗。
    cloud_inner.set_read_data(ok.clone(), b"ok".to_vec());
    let cloud_calls = cloud_inner.calls.clone();
    let cloud_fs: Arc<dyn FileSystem> = Arc::new(cloud_inner);

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (ok.clone(), "ok.txt".to_string(), cloud_fs.clone()),
            (bad.clone(), "bad.txt".to_string(), cloud_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\src"),
        dest_fs: local_fs.clone(),
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let res = run_job(job, &ui);
    assert!(res.is_err(), "一部失敗で Undo 全体は Err");

    let deletes = delete_call_paths(&cloud_calls.lock().unwrap());
    assert_eq!(
        deletes,
        vec![vec![ok.clone()]],
        "戻せた ok のみ移動先から削除されるべき: {:?}",
        deletes
    );
    assert!(
        !deletes.iter().any(|d| d.contains(&bad)),
        "戻せなかった bad は移動先に保持されるべき: {:?}",
        deletes
    );
}

// -------------------------------------------------------------------------
// #544: バッチ途中失敗でも完了済み項目を transfer_undo へ運ぶ（部分失敗の手動 Undo 基盤）
// -------------------------------------------------------------------------

#[test]
fn copy_partial_failure_carries_completed_items() {
    // 2 件のストリーミング copy で 2 件目を失敗させる（read_data 未設定 → open_read NotFound）。
    // 1 件目は完了済みとして transfer_undo に載り、失敗しても部分成果が Undo 基盤へ運ばれる。
    let src_inner = MockFileSystem::new(vec![]);
    let good = PathBuf::from("C:\\src\\good.txt");
    let bad = PathBuf::from("C:\\src\\bad.txt");
    src_inner.set_read_data(good.clone(), b"ok".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    // dest は別インスタンス → ストリーミング経路に振り分けられる。
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (good.clone(), String::new(), src_fs.clone()),
            (bad.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "2 件目失敗でジョブ全体は Err");
    let undo = undo.expect("失敗でも transfer_undo が載るべき (#544)");
    assert_eq!(
        undo.items.len(),
        1,
        "完了済みは good の 1 件のみ: {:?}",
        undo.items
    );
    assert_eq!(undo.items[0].0, good, "完了済み src は good");
    assert!(!undo.overwrote, "上書きは発生していない");
    assert!(!undo.clean, "部分失敗のため clean ではない");
}

#[test]
fn move_partial_failure_carries_completed_items() {
    // move も同様に、完了済み（コピー成功＋出所削除）項目を transfer_undo へ運ぶ。
    let src_inner = MockFileSystem::new(vec![]);
    let good = PathBuf::from("C:\\src\\good.txt");
    let bad = PathBuf::from("C:\\src\\bad.txt");
    src_inner.set_read_data(good.clone(), b"ok".to_vec());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (good.clone(), String::new(), src_fs.clone()),
            (bad.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "2 件目失敗でジョブ全体は Err");
    let undo = undo.expect("失敗でも transfer_undo が載るべき (#544)");
    assert_eq!(
        undo.items.len(),
        1,
        "完了済みは good の 1 件のみ: {:?}",
        undo.items
    );
    assert_eq!(undo.items[0].0, good, "完了済み src は good");
    assert!(!undo.overwrote, "上書きは発生していない");
}

#[test]
fn move_partial_failure_source_delete_fails_marks_retained() {
    // copy は全成功だが出所削除が失敗 → 「コピー済みだが出所も残る」中間状態（#544 Phase 2）。
    // move_source_retained が立ち、後段で可逆 Move 記録が抑止される（中間状態を放置しない）。
    let src_inner = MockFileSystem::new(vec![]);
    let a = PathBuf::from("C:\\src\\a.txt");
    let b = PathBuf::from("C:\\src\\b.txt");
    src_inner.set_read_data(a.clone(), b"a".to_vec());
    src_inner.set_read_data(b.clone(), b"b".to_vec());
    // 出所削除を失敗させる（a にエラーを仕込むと delete_items が Err を返す）。
    src_inner.set_error(a.clone(), "delete denied".to_string());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (a.clone(), String::new(), src_fs.clone()),
            (b.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "出所削除失敗でジョブは Err");
    let undo = undo.expect("失敗でも transfer_undo は載る");
    assert!(
        undo.move_source_retained,
        "出所削除失敗で move_source_retained が立つべき (#544 Phase 2)"
    );
}

/// 出所の一括削除が途中で落ちたとき、**消えなかった項目だけ**を出所が残ったものとして記録する
/// （#2543）。`a` は消え、`b` で止まる——`retained_sources` は `[(出所 FS, b)]` で、ジョブ全体の印も立つ。
///
/// 落ちる条件: 削除を試みた全件を残存にする（`a` まで入る。消えた項目の配下のタグが残骸になる）／
/// 旧 `delete_items` のまま実績を捨てる（`a` と `b` が区別できず、全件か 0 件になる）。
#[test]
fn move_marks_only_the_sources_the_partial_delete_left_behind() {
    let src_inner = MockFileSystem::new(vec![]);
    let a = PathBuf::from("C:\\src\\a.txt");
    let b = PathBuf::from("C:\\src\\b.txt");
    src_inner.set_read_data(a.clone(), b"a".to_vec());
    src_inner.set_read_data(b.clone(), b"b".to_vec());
    // モックの `delete_items_partial` は `a` を消して `b` で止まる。
    src_inner.set_error(b.clone(), "delete denied".to_string());
    let src_fs: Arc<dyn FileSystem> = Arc::new(src_inner);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = MoveJob {
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(vec![
            (a.clone(), String::new(), src_fs.clone()),
            (b.clone(), String::new(), src_fs.clone()),
        ]),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "出所削除失敗でジョブは Err");
    let undo = undo.expect("失敗でも transfer_undo は載る");
    assert_eq!(
        undo.retained_sources.len(),
        1,
        "消えなかった b だけが出所の残った項目（消えた a は入らない）: {:?}",
        undo.retained_sources
    );
    let retained = &undo.retained_sources[0];
    assert_eq!(retained.1, b, "残ったのは b");
    assert!(
        crate::domain::file_system::is_same_filesystem(retained.0.0.as_ref(), src_fs.as_ref()),
        "鍵には出所 FS が付く"
    );
    assert!(
        undo.move_source_retained,
        "項目が 1 件でも残ればジョブ全体の印も立つ"
    );
}

// -------------------------------------------------------------------------
// 削除の per-item FS 化（#1757）
// -------------------------------------------------------------------------

/// 恒久削除の呼び出しを取り出す（[`delete_call_paths`] の恒久版）。
fn permanent_delete_call_paths(calls: &[CallLog]) -> Vec<Vec<PathBuf>> {
    calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(p) => Some(p.clone()),
            _ => None,
        })
        .collect()
}

/// 複数 FS にまたがる削除は、**FS ごとに束ね直して**それぞれの `delete_items` へ届くこと（#1757）。
///
/// 横断集約一覧（`tag://{id}`, #1318）の 1 回の選択はローカルとクラウドにまたがりうる。代表 1 つの
/// FS へ全パスを投げると、別 FS のパスをその FS が消しにいく（#1545 の事故形）。
#[test]
fn delete_job_groups_by_src_fs() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let b1 = PathBuf::from("gdrive://b1");
    let a2 = PathBuf::from("C:\\a\\2.txt");

    // 交互に並べても、届く単位は FS ごとにまとまる（1 FS あたり 1 回）。
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a.clone()),
            (b1.clone(), "報告書".into(), fs_b.clone()),
            (a2.clone(), "2.txt".into(), fs_a.clone()),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    run_job(job, &ui).expect("どちらの FS も成功する");

    assert_eq!(
        delete_call_paths(&fs_a_calls.lock().unwrap()),
        vec![vec![a1, a2]],
        "fs_a には自分の分だけが 1 回で届く"
    );
    assert_eq!(
        delete_call_paths(&fs_b_calls.lock().unwrap()),
        vec![vec![b1]],
        "fs_b には自分の分だけが 1 回で届く"
    );
}

/// 恒久削除も同じくグループ単位で `delete_items_permanently` へ届くこと（#862 / #1757）。
#[test]
fn permanent_delete_job_groups_by_src_fs() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    let fs_a_calls = fs_a_inner.calls.clone();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    let fs_b_calls = fs_b_inner.calls.clone();
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let b1 = PathBuf::from("gdrive://b1");
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a.clone()),
            (b1.clone(), "報告書".into(), fs_b.clone()),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    run_job(job, &ui).expect("どちらの FS も成功する");

    assert_eq!(
        permanent_delete_call_paths(&fs_a_calls.lock().unwrap()),
        vec![vec![a1]]
    );
    assert_eq!(
        permanent_delete_call_paths(&fs_b_calls.lock().unwrap()),
        vec![vec![b1]]
    );
}

/// **グループの途中で失敗しても、そこまでに消えた分は `transfer_undo` に載ること**（#1720 の型）。
///
/// ここを落とすと `undo_info.items` が空になり、実際に消えた項目を伝える手段が無くなる。
/// **失敗経路でこれを読む消費者はまだ居ない**（`apply_completion` の `ForwardDelete` 腕は
/// `success` のときだけ積む）——それを直すのは #1764 で、本テストが固定するのは
/// 「材料がジョブ層で失われないこと」だけである。
#[test]
fn a_partially_failed_delete_still_records_what_was_trashed() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    fs_a_inner.set_trash_capture(true); // ローカル相当（捕捉対応）
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let b1 = PathBuf::from("gdrive://b1");
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_error(b1.clone(), "delete denied".to_string());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let a1 = PathBuf::from("C:\\a\\1.txt");
    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs_a),
            (b1, "報告書".into(), fs_b),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "2 つめのグループが失敗すればジョブは Err");
    let undo = undo.expect("失敗でも transfer_undo は載る（#1720）");
    assert_eq!(
        undo.items.iter().map(|(src, _)| src).collect::<Vec<_>>(),
        vec![&a1],
        "消えた分だけが実績として載ること"
    );
    assert!(undo.changed_any, "消えたので実変更の印が立つ");
    assert!(!undo.clean, "失敗した削除は可逆にしない");
}

/// **捕捉非対応の FS が先に成功した削除でも「消えた」と伝わること**
/// （PR#1773 レビュー P1 の再指摘）。
///
/// クラウド FS の `delete_items` は成功しても `Ok(Vec::new())` を返すので、捕捉件数で
/// 「消えたか」を測ると 0 件＝何も起きなかった、と読める。実際にはサーバー側ごみ箱へ
/// 移動済みで、その後のグループが失敗すると履歴に何も載らず直後の `Z` が一つ前の操作を
/// 取り消す。順序（捕捉非対応が先）ごと固定する。
#[test]
fn a_failed_delete_reports_the_change_even_when_the_first_group_captured_nothing() {
    // 捕捉非対応（既定のモック）＝ `Ok(Vec::new())` を返す。
    let fs_cloud: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let local_path = PathBuf::from("C:\\a\\1.txt");
    let local_inner = MockFileSystem::new(vec![]);
    local_inner.set_trash_capture(true);
    local_inner.set_error(local_path.clone(), "delete denied".to_string());
    let fs_local: Arc<dyn FileSystem> = Arc::new(local_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("gdrive://x"), "報告書".into(), fs_cloud),
            (local_path, "1.txt".into(), fs_local),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "2 つめのグループが失敗すればジョブは Err");
    let undo = undo.expect("失敗でも transfer_undo は載る");
    assert!(
        undo.items.is_empty(),
        "前提: 捕捉非対応なので復元の材料は 1 件も無い"
    );
    assert!(
        undo.changed_any,
        "捕捉できていなくても消えたのだから実変更の印は立つ"
    );
}

/// 恒久削除が**途中で失敗しても「失った」ことは伝わる**こと（#1757 / PR#1773 レビュー P1）。
///
/// 恒久削除にごみ箱内パスは生まれないので、`items` の空・非空では「消えた」を表せない。
/// [`TransferUndoInfo::changed_any`] が立たないと、完了通知は `success == false` だけを見て
/// 履歴に何も積まず、**戻せない形で消えているのに**直後の `Z` が一つ前の操作を取り消す。
#[test]
fn a_partially_failed_permanent_delete_reports_that_something_was_destroyed() {
    let fs_a: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let b1 = PathBuf::from("sftp://host/b1");
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_error(b1.clone(), "delete denied".to_string());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("C:\\a\\1.txt"), "1.txt".into(), fs_a),
            (b1, "b1".into(), fs_b),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "2 つめのグループが失敗すればジョブは Err");
    let undo = undo.expect("失った実績は失敗でも載る");
    assert!(
        undo.changed_any,
        "1 グループでも消えたら changed_any が立つ"
    );
    assert!(
        undo.items.is_empty() && !undo.clean,
        "恒久削除に復元の材料は無い"
    );
}

/// 1 グループめで失敗した恒久削除は「失った」と言わないこと（実変更が無い）。
#[test]
fn a_permanent_delete_that_destroyed_nothing_reports_nothing() {
    let a1 = PathBuf::from("C:\\a\\1.txt");
    let inner = MockFileSystem::new(vec![]);
    inner.set_error(a1.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![(a1, "1.txt".into(), fs)]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err());
    assert!(
        undo.is_none_or(|u| !u.changed_any),
        "1 件も消えていないなら changed_any は立たない"
    );
}

/// **1 つの FS の中で部分的に失敗した削除も、消えた分を実績として運ぶこと**（#1764）。
///
/// FS 境界の `delete_items` は「`Ok` なら全件」の契約なので、グループ内の部分失敗を
/// `Result` では表せない——`Err` にすると消えた項目の [`TrashedItem`] がジョブ層へ届かず、
/// 履歴に何も載らないまま直後の `Z` が一つ前の無関係な操作を取り消す。実績同梱の
/// `delete_items_partial` を呼ぶのはそのため。**グループ間の失敗（#1757）とは別の穴**で、
/// 単一 FS しか使わない通常の削除ではこちらしか通らない。
#[test]
fn a_delete_that_fails_midway_through_one_fs_still_reports_what_it_removed() {
    let gone = PathBuf::from("C:\\a\\gone.txt");
    let locked = PathBuf::from("C:\\a\\locked.txt");
    let inner = MockFileSystem::new(vec![]);
    inner.set_trash_capture(true);
    inner.set_error(locked.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (gone.clone(), "gone.txt".into(), fs.clone()),
            (locked, "locked.txt".into(), fs),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err(), "取りこぼしがあればジョブは Err");
    let undo = undo.expect("失敗でも実績は載る");
    assert_eq!(
        undo.items.iter().map(|(src, _)| src).collect::<Vec<_>>(),
        vec![&gone],
        "消えた側のごみ箱内パスが復元の材料として届く"
    );
    assert_eq!(
        undo.deleted_paths,
        vec![gone],
        "どれが消えたかも運ぶ（履歴の絞り込みとタグ追従がこれを読む）"
    );
    assert!(undo.changed_any, "実変更の印も立つ");
    assert!(undo.clean, "出所 FS は 1 つ（取りこぼしとは別の軸）");
}

/// 恒久削除も同じ——1 つの FS の中で途中まで消えたなら、それを伝えること（#1764）。
///
/// 復元の材料は生まれないので、伝わるのは [`TransferUndoInfo::changed_any`] だけ。それが
/// 立たないと、**戻せない形で消えているのに**履歴へ何も積まれない（#1758 / #541 の柱）。
#[test]
fn a_permanent_delete_that_fails_midway_through_one_fs_reports_the_destruction() {
    let gone = PathBuf::from("sftp://host/gone");
    let locked = PathBuf::from("sftp://host/locked");
    let inner = MockFileSystem::new(vec![]);
    inner.set_error(locked.clone(), "delete denied".to_string());
    let fs: Arc<dyn FileSystem> = Arc::new(inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (gone.clone(), "gone".into(), fs.clone()),
            (locked, "locked".into(), fs),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_err());
    let undo = undo.expect("失った実績は失敗でも載る");
    assert!(
        undo.changed_any,
        "1 件でも恒久削除できたなら「失った」と伝える"
    );
    assert!(undo.items.is_empty(), "恒久削除に復元の材料は無い");
    assert_eq!(
        undo.deleted_paths,
        vec![gone],
        "材料が無くても**どれが**消えたかは運ぶ（タグ追従がこれで絞る）"
    );
}

/// 出所 FS が複数なら、**全件捕捉できても**可逆にしないこと（#1757）。
///
/// 逆操作（`restore_items`）も再削除も 1 つの FS へ投げる形なので、複数 FS の削除は
/// 可逆レコードに載せられない。投入側（`PendingDelete::from_sources`）と二重に倒しておく。
#[test]
fn a_multi_fs_delete_is_never_clean() {
    let fs_a_inner = MockFileSystem::new(vec![]);
    fs_a_inner.set_trash_capture(true);
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_trash_capture(true);
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (PathBuf::from("C:\\a\\1.txt"), "1.txt".into(), fs_a),
            (PathBuf::from("D:\\b\\1.txt"), "1.txt".into(), fs_b),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_ok(), "どちらも成功する");
    let undo = undo.expect("transfer_undo は載る");
    assert_eq!(undo.items.len(), 2, "実績は両 FS 分そろう");
    assert!(!undo.clean, "出所 FS が複数の削除は可逆にしない");
}

/// 単一 FS の削除は従来どおり——1 回の呼び出しで、全件捕捉できれば可逆（#563）。
#[test]
fn a_single_fs_delete_stays_reversible() {
    let inner = MockFileSystem::new(vec![]);
    inner.set_trash_capture(true);
    let calls = inner.calls.clone();
    let fs: Arc<dyn FileSystem> = Arc::new(inner);
    let a1 = PathBuf::from("C:\\a\\1.txt");
    let a2 = PathBuf::from("C:\\a\\2.txt");

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (a1.clone(), "1.txt".into(), fs.clone()),
            (a2.clone(), "2.txt".into(), fs.clone()),
        ]),
        hwnd: None,
        permanent: false,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);

    assert!(res.is_ok());
    assert_eq!(
        delete_call_paths(&calls.lock().unwrap()),
        vec![vec![a1, a2]],
        "単一 FS なら呼び出しは 1 回のまま"
    );
    let undo = undo.expect("transfer_undo は載る");
    assert!(undo.clean, "単一 FS で全件捕捉できたなら可逆");
}

// -------------------------------------------------------------------------
// #2073: 実績の出所 FS（`item_src_fs` / `deleted_src_fs`）
// -------------------------------------------------------------------------

/// **同じ境界パスを持つ別インスタンスの出所 FS**から転送した 2 件が、`TransferUndoInfo` の
/// `item_src_fs` にどちらの FS から来たかを `items` と同順・同数で運ぶこと（#2073）。
///
/// 横断集約一覧（`tag://{id}`）では `sftp://host-a/home/a.txt` と `sftp://host-b/home/a.txt`
/// の境界パスがどちらも `/home/a.txt` になり、パスだけでは項目を区別できない——ここでは同じ
/// 状況を 2 つの別インスタンスの `MockFileSystem` で再現する。1 件目はネイティブ転送
/// （`add_native`）、2 件目はストリーミング転送（`add_streaming`）を通すことで、
/// `TransferUndoAccumulator` の 2 つの合流点のどちらかで FS の列を push し忘れる、または
/// `items` との対応順を取り違える変異を検出する。
#[test]
fn transfer_outcome_carries_the_source_fs_of_each_item() {
    use crate::application::job_manager::SourceFs;
    use crate::domain::file_system::is_same_filesystem;

    let p = PathBuf::from("/home/a.txt");

    // fs_a は宛先と同一インスタンス（→ ネイティブ copy_items_partial）。
    let fs_a_inner = MockFileSystem::new(vec![]).capture_transfer_dests();
    let fs_a: Arc<dyn FileSystem> = Arc::new(fs_a_inner);

    // fs_b は別インスタンス（→ ストリーミング）。境界パスは fs_a と全く同じ。
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_read_data(p.clone(), b"from fs_b".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);

    let items = srcs(vec![
        (p.clone(), "a.txt".into(), fs_a.clone()),
        (p.clone(), "a.txt".into(), fs_b.clone()),
    ]);
    let job = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: false,
    };

    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);
    assert!(res.is_ok(), "copy job failed: {:?}", res);
    let undo = undo.expect("transfer_undo は載る");

    assert_eq!(
        undo.items.len(),
        2,
        "同じ境界パスの 2 件がどちらも実績に載ること"
    );
    assert_eq!(
        undo.item_src_fs.len(),
        undo.items.len(),
        "item_src_fs は items と同順・同数であること"
    );
    let SourceFs(first) = &undo.item_src_fs[0];
    let SourceFs(second) = &undo.item_src_fs[1];
    assert!(
        is_same_filesystem(first.as_ref(), fs_a.as_ref()),
        "1 件目（ネイティブ転送グループ）は fs_a から来たこと"
    );
    assert!(
        !is_same_filesystem(first.as_ref(), fs_b.as_ref()),
        "1 件目を fs_b と取り違えていないこと"
    );
    assert!(
        is_same_filesystem(second.as_ref(), fs_b.as_ref()),
        "2 件目（ストリーミング転送グループ）は fs_b から来たこと"
    );
    assert!(
        !is_same_filesystem(second.as_ref(), fs_a.as_ref()),
        "2 件目を fs_a と取り違えていないこと"
    );
}

/// **同じ境界パスを持つ別インスタンスの出所 FS**から恒久削除した 2 件が、
/// `TransferUndoInfo::deleted_src_fs` にどちらの FS から来たかを `deleted_paths` と
/// 同順・同数で運ぶこと（#2073）。
///
/// `DeleteJob::execute` はグループ単位で `deleted_paths.extend(outcome.deleted)` する直前に
/// `deleted_src_fs` を伸ばす——ここを忘れる、またはグループの順序を取り違えると本テストが落ちる。
#[test]
fn delete_outcome_carries_the_source_fs_of_each_deleted_path() {
    use crate::application::job_manager::SourceFs;
    use crate::domain::file_system::is_same_filesystem;

    let p = PathBuf::from("/home/a.txt");

    let fs_a: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    let fs_b: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let job = DeleteJob {
        virtual_trash: None,
        items: srcs(vec![
            (p.clone(), "a.txt".into(), fs_a.clone()),
            (p.clone(), "a.txt".into(), fs_b.clone()),
        ]),
        hwnd: None,
        permanent: true,
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let (res, undo) = run_job_capture(job, &ui);
    assert!(res.is_ok(), "delete job failed: {:?}", res);
    let undo = undo.expect("transfer_undo は載る");

    assert_eq!(
        undo.deleted_paths.len(),
        2,
        "同じ境界パスの 2 件がどちらも消えた実績に載ること"
    );
    assert_eq!(
        undo.deleted_src_fs.len(),
        undo.deleted_paths.len(),
        "deleted_src_fs は deleted_paths と同順・同数であること"
    );
    let SourceFs(first) = &undo.deleted_src_fs[0];
    let SourceFs(second) = &undo.deleted_src_fs[1];
    assert!(
        is_same_filesystem(first.as_ref(), fs_a.as_ref()),
        "1 件目は fs_a から消えたこと"
    );
    assert!(
        !is_same_filesystem(first.as_ref(), fs_b.as_ref()),
        "1 件目を fs_b と取り違えていないこと"
    );
    assert!(
        is_same_filesystem(second.as_ref(), fs_b.as_ref()),
        "2 件目は fs_b から消えたこと"
    );
    assert!(
        !is_same_filesystem(second.as_ref(), fs_a.as_ref()),
        "2 件目を fs_a と取り違えていないこと"
    );
}

/// サーバー内コピーを模す FS（#1387）。`copy_items_partial` は成功で返り、実際に送った項目の
/// 控え（`server_copied`）だけを `sent` のとおりに申告する。
struct ServerCopyFs {
    inner: MockFileSystem,
    sent: Option<Vec<PathBuf>>,
}

impl FileSystem for ServerCopyFs {
    fn list_directory(
        &self,
        path: &std::path::Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        self.inner.list_directory(path, sink, cancel)
    }
    fn exists(&self, path: &std::path::Path) -> bool {
        self.inner.exists(path)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.inner.list_drives()
    }
    fn get_item(&self, path: &std::path::Path) -> Result<FileItem, AppError> {
        self.inner.get_item(path)
    }
    fn open_read(&self, path: &std::path::Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for ServerCopyFs {
    fn create_dir_impl(
        &self,
        parent_path: &std::path::Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir(parent_path, name, owner)
    }
    fn create_file(
        &self,
        parent_path: &std::path::Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_file(parent_path, base_name, owner)
    }
    fn rename(
        &self,
        target: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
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
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("ジョブ層は copy_items_partial を呼ぶこと（#1720）");
    }
    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        panic!("このテストは移動しない");
    }
    fn duplicate_item(
        &self,
        src: &std::path::Path,
        dest_dir: &std::path::Path,
        new_name: &str,
        owner: Option<isize>,
        cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        self.inner
            .duplicate_item(src, dest_dir, new_name, owner, cancellation_token)
    }
    fn update_timestamps(
        &self,
        path: &std::path::Path,
        created: Option<std::time::SystemTime>,
        modified: Option<std::time::SystemTime>,
        accessed: Option<std::time::SystemTime>,
        owner: Option<isize>,
    ) -> Result<(), AppError> {
        self.inner
            .update_timestamps(path, created, modified, accessed, owner)
    }
    fn set_attributes(&self, path: &std::path::Path, attributes: u32) -> Result<(), AppError> {
        self.inner.set_attributes(path, attributes)
    }
    fn open_write(
        &self,
        path: &std::path::Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }
    fn copy_items_partial(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &std::path::Path,
        _owner: Option<isize>,
        _conflict: &mut ConflictResolver,
        _progress: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancel: Option<&AtomicBool>,
        _collect_verify_pairs: bool,
    ) -> (NativeCopyOutcome, Result<(), AppError>) {
        (
            NativeCopyOutcome {
                server_copied: self.sent.clone(),
                ..NativeCopyOutcome::default()
            },
            Ok(()),
        )
    }
}

/// 検証 ON のコピーをサーバー内コピー FS で 1 本流し、一覧の `NotVerified` の出所を返す。
fn not_verified_srcs(sent: Option<Vec<PathBuf>>, srcs_in: &[&str]) -> Vec<PathBuf> {
    let fs: Arc<dyn FileSystem> = Arc::new(ServerCopyFs {
        inner: MockFileSystem::new(vec![]),
        sent,
    });
    let items = srcs(
        srcs_in
            .iter()
            .map(|p| (PathBuf::from(p), p.to_string(), fs.clone()))
            .collect(),
    );
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs.clone(),
        hwnd: None,
        verify: true,
    }
    .execute(&ctx);
    assert!(res.is_ok(), "{res:?}");
    let report = ctx.transfer_report.borrow_mut().take();
    report
        .map(|r| {
            r.unfinished
                .into_iter()
                .filter(|u| u.kind == crate::domain::file_system::UnfinishedKind::NotVerified)
                .map(|u| u.src)
                .collect()
        })
        .unwrap_or_default()
}

/// 送った項目を控えない FS（`server_copied: None`）のサーバー内コピーは、検証 ON なら
/// **全件を「未検証」と報せる**（#1387）。黙って成功させると、照合も「未検証」の行も無いまま
/// 検証したように見える。`Some(空)`（控えたうえで全件スキップ）は何も報せない。
///
/// `None` を「何も報せない」に倒す変異で落ち、`Some(空)` を全件扱いにする変異でも落ちる。
#[test]
fn server_copy_without_records_reports_every_item_as_not_verified() {
    let a = "C:\\src\\a.txt";
    let b = "C:\\src\\b.txt";
    assert_eq!(
        not_verified_srcs(None, &[a, b]),
        vec![PathBuf::from(a), PathBuf::from(b)],
        "控えの無い FS は全件を未検証にする"
    );
    assert!(
        not_verified_srcs(Some(vec![]), &[a, b]).is_empty(),
        "控えたうえで 0 件なら何も報せない"
    );
    assert_eq!(
        not_verified_srcs(Some(vec![PathBuf::from(b)]), &[a, b]),
        vec![PathBuf::from(b)],
        "控えがあれば送った項目だけ"
    );
}

/// 検証 ON のコピーで、「未検証」(`NotVerifiable`) の行と照合の行が**それぞれの出所 FS** と対で
/// 報告へ載る（#2648）。同じ境界パス `/home/a.txt` を、サーバー内コピーの FS（宛先と同一＝ネイティブ
/// 経路、控え無し＝`NotVerifiable`）と別インスタンスの FS（ストリーミング）から出す。
///
/// 落ちる条件: `NotVerifiable` が出所 FS を持たない／照合の行に別グループの FS を付ける。
#[test]
fn verify_rows_carry_the_fs_of_their_group() {
    let p = PathBuf::from("/home/a.txt");
    let fs_a: Arc<dyn FileSystem> = Arc::new(ServerCopyFs {
        inner: MockFileSystem::new(vec![]),
        sent: None,
    });
    let fs_b_inner = MockFileSystem::new(vec![]);
    fs_b_inner.set_read_data(p.clone(), b"from fs_b".to_vec());
    let fs_b: Arc<dyn FileSystem> = Arc::new(fs_b_inner);
    let items = srcs(vec![
        (p.clone(), "a.txt".into(), fs_a.clone()),
        (p.clone(), "a.txt".into(), fs_b.clone()),
    ]);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = CopyJob {
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_a.clone(),
        hwnd: None,
        verify: true,
    }
    .execute(&ctx);
    assert!(res.is_ok(), "{res:?}");
    let report = ctx.transfer_report.borrow_mut().take().expect("報告");

    assert_eq!(report.unfinished_src_fs.len(), report.unfinished.len());
    let not_verified: Vec<usize> = report
        .unfinished
        .iter()
        .enumerate()
        .filter(|(_, u)| u.kind == crate::domain::file_system::UnfinishedKind::NotVerified)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(not_verified.len(), 1, "{:?}", report.unfinished);
    for (i, row) in report.unfinished.iter().enumerate() {
        let want = if i == not_verified[0] { &fs_a } else { &fs_b };
        assert!(
            crate::domain::file_system::is_same_filesystem(
                report.unfinished_src_fs[i].0.as_ref(),
                want.as_ref()
            ),
            "行 {row:?} に別グループの FS が付いている"
        );
    }
}
