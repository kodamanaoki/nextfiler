//! フォルダーサイズ計算（#39）の走査ジョブ。
//!
//! 走査そのもの（再帰・reparse point・読めない枝）は `application::folder_size` のユニット
//! テストが押さえているので、ここは**ジョブとしての振る舞い**——複数対象の足し合わせ、
//! 1 件失敗しても続けること、キャンセルの伝播、そして**通知の局面と順序**を見る。
//!
//! 通知の順序が要点になるのは、UI がこの経路だけで結果を知るため。完了を告げるより先に
//! 収集先を読まれると空の結果が出るし、中断を完了と区別できないと**途中までの合計が
//! 最終値の顔で表示される**。

use super::super::*;
use crate::application::folder_size::{FolderSizeEntry, FolderSizeTarget, FolderSizeTotals};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::MockFileSystem;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// 通知を局面つきで記録するテスト用 `FolderSizeNotifier`。
///
/// 完了時点で収集先に何件積まれていたかも一緒に控える。「完了を告げる前に結果を積み終えて
/// いるか」は、後から `collected` を見るだけでは分からない（テスト実行時には既に揃っている）。
#[derive(Default)]
struct RecordingNotifier {
    seen: Mutex<Vec<(FolderSizePhase, FolderSizeTotals, usize)>>,
    collected: Mutex<Option<Arc<Mutex<Vec<FolderSizeEntry>>>>>,
}

impl FolderSizeNotifier for RecordingNotifier {
    fn notify_folder_size(&self, payload: FolderSizeUpdate) {
        let entries = self
            .collected
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.lock().unwrap().len())
            .unwrap_or(0);
        self.seen
            .lock()
            .unwrap()
            .push((payload.phase, payload.totals, entries));
    }
}

impl RecordingNotifier {
    fn phases(&self) -> Vec<FolderSizePhase> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _, _)| *p)
            .collect()
    }

    /// 最後の通知（＝完了か中断）。
    fn last(&self) -> (FolderSizePhase, FolderSizeTotals, usize) {
        *self.seen.lock().unwrap().last().expect("通知が 1 件も無い")
    }
}

fn vpath(path: &str) -> VirtualPath {
    VirtualPath::from_physical(PathBuf::from(path))
}

fn file_item(name: &str, parent: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(parent).join(name),
        FileType::File,
        size,
        None,
        0,
    )
}

fn dir_target(path: &str, name: &str) -> FolderSizeTarget {
    FolderSizeTarget {
        path: vpath(path),
        name: name.to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: None,
    }
}

fn file_target(path: &str, name: &str, size: u64) -> FolderSizeTarget {
    FolderSizeTarget {
        path: vpath(path),
        name: name.to_string(),
        size,
        is_dir: false,
        cache_key: None,
        modified: None,
    }
}

/// ジョブを単体で（ワーカースレッドを介さず）実行する。
fn run(job: &dyn FileJob, token: &AtomicBool) -> Result<(), AppError> {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &|_| {};
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// ジョブと、その通知先・収集先を組み立てる。
fn size_job(
    fs: &Arc<MockFileSystem>,
    targets: Vec<FolderSizeTarget>,
) -> (
    FolderSizeJob,
    Arc<RecordingNotifier>,
    Arc<Mutex<Vec<FolderSizeEntry>>>,
) {
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets,
        fs: fs.clone(),
        collected: collected.clone(),
        notifier: notifier.clone(),
        mask: None,
        on_disk: false,
    };
    (job, notifier, collected)
}

/// 複数対象を足し合わせ、対象ごとの内訳も残す。読み取り専用なので `Concurrent` レーン、
/// 完了通知は汎用経路に載せない（`Dedicated`）。
#[test]
fn folder_size_job_sums_targets_and_keeps_the_breakdown() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\a"),
        vec![file_item("x.txt", r"C:\work\a", 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\b"),
        vec![file_item("y.txt", r"C:\work\b", 200)],
    );
    let (job, notifier, collected) = size_job(
        &fs,
        vec![
            dir_target(r"C:\work\a", "a"),
            dir_target(r"C:\work\b", "b"),
            file_target(r"C:\work\c.txt", "c.txt", 7),
        ],
    );

    assert_eq!(job.op_type(), file_op::FOLDER_SIZE);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FOLDER_SIZE),
        file_op::CompletionRoute::Dedicated,
        "汎用経路に載せると進捗ダイアログが開き、完了で再列挙まで走る"
    );
    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let (phase, totals, entries_at_finish) = notifier.last();
    assert_eq!(phase, FolderSizePhase::Finished);
    assert_eq!(totals.bytes, 307, "3 対象の合計");
    assert_eq!(totals.files, 3);
    assert!(!totals.is_partial());
    assert_eq!(
        entries_at_finish, 3,
        "完了を告げる前に結果を積み終えているべき（UI はこの通知で収集先を読む）"
    );

    let entries = collected.lock().unwrap();
    let by_name: Vec<(&str, u64)> = entries
        .iter()
        .map(|e| {
            (
                e.target.name.as_str(),
                e.outcome.as_ref().expect("読めるはず").bytes,
            )
        })
        .collect();
    assert_eq!(by_name, vec![("a", 100), ("b", 200), ("c.txt", 7)]);
}

/// 1 件読めなくても他の対象は返す。読めなかった対象は但し書きに数える——数えないと、
/// **1 つも読めていないのに `0 B` が確定値の顔で出る**。
#[test]
fn a_target_that_cannot_be_read_does_not_kill_the_batch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\work\ok"),
        vec![file_item("x.txt", r"C:\work\ok", 50)],
    );
    // `denied` は登録しない＝列挙が失敗する。
    let (job, notifier, collected) = size_job(
        &fs,
        vec![
            dir_target(r"C:\work\denied", "denied"),
            dir_target(r"C:\work\ok", "ok"),
        ],
    );

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let (phase, totals, _) = notifier.last();
    assert_eq!(phase, FolderSizePhase::Finished);
    assert_eq!(totals.bytes, 50, "読めた対象の合計は返すべき");
    assert_eq!(totals.unreadable, 1);
    assert!(totals.is_partial(), "但し書きが要る状態のはず");

    let entries = collected.lock().unwrap();
    assert_eq!(entries.len(), 2, "失敗した対象も内訳に残す");
    assert!(entries[0].outcome.is_err(), "失敗は理由付きで残る");
    assert!(entries[1].outcome.is_ok());
}

/// キャンセルは完了と区別して通知する。`Finished` を送ってしまうと、途中までの合計が
/// 最終値として表示に残る。
#[test]
fn cancellation_is_reported_as_cancelled_not_finished() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let (job, notifier, _) = size_job(&fs, vec![dir_target(r"C:\work\a", "a")]);

    let err = run(&job, &AtomicBool::new(true)).unwrap_err();

    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(
        notifier.phases(),
        vec![FolderSizePhase::Cancelled],
        "中断だけを告げるべき（完了を混ぜない）"
    );
}

/// 対象が空ならジョブを起こさない（`JobManager` 側の入口）。起こすと、何も測らない通知が
/// 1 往復して表示だけが「フォルダーサイズ 0 B」に変わる。
#[test]
fn an_empty_target_list_does_not_create_a_job() {
    let jm = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));

    let id = jm.request_folder_size(
        Vec::new(),
        fs,
        Arc::new(Mutex::new(Vec::new())),
        None,
        false,
    );

    assert!(id.is_none());
}

/// ローカルのフォルダーは、投入時の `modified`（一覧の値。ここでは陳腐化を確かめるため
/// `UNIX_EPOCH` を渡す）ではなく、`FolderSizeJob` が計算前に直接 stat した値を記録する
/// （#2327）。一覧の mtime のまま記録すると、次に開いたときのキャッシュ照合が
/// 常に不一致になる（#1415 の実測）。
#[test]
fn folder_size_job_records_the_direct_stat_mtime() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("フォルダー作成");
    std::fs::write(dir.join("x.txt"), b"hello").expect("ファイル作成");

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let target = FolderSizeTarget {
        path: VirtualPath::from_physical(dir.clone()),
        name: "target".to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: Some(std::time::UNIX_EPOCH),
    };
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets: vec![target],
        fs,
        collected: collected.clone(),
        notifier,
        mask: None,
        on_disk: false,
    };

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    assert_eq!(entries.len(), 1);
    let recorded = entries[0]
        .target
        .modified
        .expect("直接 stat の値が記録されるはず");
    assert_ne!(
        recorded,
        std::time::UNIX_EPOCH,
        "投入時の一覧値のまま残ってはいけない"
    );
    let expected = std::fs::metadata(&dir)
        .expect("stat")
        .modified()
        .expect("mtime");
    let diff = recorded
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    assert!(
        diff.as_secs() < 1,
        "直接 stat の値と一致するはず: recorded={recorded:?}, expected={expected:?}"
    );
}

/// 実 FS の 1 フォルダー（5000 バイト。小さいファイルは MFT 常駐で占有 0 になりうるので大きめのファイル 1 つ）を `on_disk` 指定で測った合計。
fn measure_real_folder(on_disk: bool) -> FolderSizeTotals {
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("フォルダー作成");
    std::fs::write(dir.join("x.txt"), vec![7u8; 5000]).expect("ファイル作成");

    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let target = FolderSizeTarget {
        path: VirtualPath::from_physical(dir),
        name: "target".to_string(),
        size: 0,
        is_dir: true,
        cache_key: None,
        modified: None,
    };
    let notifier = Arc::new(RecordingNotifier::default());
    let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
    *notifier.collected.lock().unwrap() = Some(collected.clone());
    let job = FolderSizeJob {
        targets: vec![target],
        fs,
        collected: collected.clone(),
        notifier: notifier.clone(),
        mask: None,
        on_disk,
    };

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    let totals = entries[0].outcome.clone().expect("測れるはず");
    // 完了通知の総計にも同じ値が乗る（`add` 経由）。
    assert_eq!(notifier.last().1.allocated, totals.allocated);
    totals
}

/// `on_disk == false` は probe を呼ばず、占有関連はすべて 0 のまま（従来の計測を変えない）。
#[test]
fn folder_size_job_without_on_disk_leaves_allocation_zero() {
    let totals = measure_real_folder(false);

    assert_eq!(totals.bytes, 5000);
    assert_eq!(totals.allocated, 0);
    assert_eq!(totals.alloc_unknown, 0);
    assert_eq!(totals.deduped_links, 0);
}

/// `on_disk == true` は実 FS の占有（クラスタ丸め。1 バイト以上のファイルで > 0）を求める。
#[test]
fn folder_size_job_with_on_disk_measures_allocation() {
    let totals = measure_real_folder(true);

    assert_eq!(totals.bytes, 5000, "論理サイズは変わらない");
    assert!(totals.allocated > 0, "実際: {}", totals.allocated);
    assert_eq!(totals.alloc_unknown, 0);
}

/// Physical でない対象は `on_disk: true` でも占有を求められないので、論理サイズで代用して
/// 完了通知の総計に `alloc_unknown == files` / `allocated == bytes` が乗る。
#[test]
fn folder_size_job_on_disk_substitutes_for_non_physical_target() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\cloud"),
        vec![
            file_item("a.txt", r"C:\cloud", 10),
            file_item("b.txt", r"C:\cloud", 20),
        ],
    );
    let target = FolderSizeTarget {
        path: VirtualPath::Shell(r"C:\cloud".to_string()),
        ..dir_target(r"C:\cloud", "cloud")
    };
    let (mut job, notifier, collected) = size_job(&fs, vec![target]);
    job.on_disk = true;

    assert!(run(&job, &AtomicBool::new(false)).is_ok());

    let entries = collected.lock().unwrap();
    let totals = entries[0].outcome.clone().expect("測れるはず");
    assert_eq!(totals.files, 2);
    assert_eq!(totals.alloc_unknown, totals.files);
    assert_eq!(totals.allocated, totals.bytes);
    let last = notifier.last().1;
    assert_eq!(last.alloc_unknown, 2);
    assert_eq!(last.allocated, 30);
}

/// フォルダーサイズ・ディスク使用量とも、実 FS（`LocalFileSystem`）で tag を合成した DFS link /
/// HSM のフォルダーへ降りず、`skipped_links` に数える（#2409）。tag は `list_directory` に
/// `0x410`＋tag で載り、中の列挙は担当フィルターが無いので 1920 で失敗する。
///
/// 落ちる条件: `measure_tree` のフォルダーの判定を `is_link_reparse_point()` に戻す（降りて 1920
/// になり、`unreadable` 2・`dirs` 2 になる。修正前に実測）。Cloud tag は消せなくなるので合成しない。
#[test]
fn folder_size_job_skips_synthetic_opaque_reparse_folders() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::links::set_reparse_tag;

    let temp_dir = tempfile::TempDir::new().expect("tempdir");
    let dir = temp_dir.path().join("target");
    std::fs::create_dir(&dir).expect("フォルダー作成");
    std::fs::write(dir.join("x.txt"), vec![7u8; 5000]).expect("ファイル作成");
    for (name, tag) in [("dfs", 0x8000_000A), ("hsm", 0x8000_0004)] {
        let d = dir.join(name);
        std::fs::create_dir(&d).expect("フォルダー作成");
        set_reparse_tag(&d, tag);
    }

    for on_disk in [false, true] {
        let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
        let collected: Arc<Mutex<Vec<FolderSizeEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let job = FolderSizeJob {
            targets: vec![FolderSizeTarget {
                path: VirtualPath::from_physical(dir.clone()),
                name: "target".to_string(),
                size: 0,
                is_dir: true,
                cache_key: None,
                modified: None,
            }],
            fs,
            collected: collected.clone(),
            notifier: Arc::new(RecordingNotifier::default()),
            mask: None,
            on_disk,
        };
        assert!(run(&job, &AtomicBool::new(false)).is_ok());

        let totals = collected.lock().unwrap()[0]
            .outcome
            .clone()
            .expect("測れるはず");
        assert_eq!(totals.skipped_links, 2, "on_disk={on_disk}: {totals:?}");
        assert_eq!(
            totals.unreadable, 0,
            "on_disk={on_disk}: 読めなかったのではなく飛ばした: {totals:?}"
        );
        assert_eq!(totals.dirs, 0, "on_disk={on_disk}");
        assert_eq!(totals.files, 1, "on_disk={on_disk}");
        assert_eq!(totals.bytes, 5000, "on_disk={on_disk}");
    }
}
