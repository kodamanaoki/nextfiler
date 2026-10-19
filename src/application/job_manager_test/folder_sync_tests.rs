//! フォルダー同期（#940）のジョブ。走査（`SyncScanJob`）と実行（`SyncApplyJob`）を、
//! 判定ロジック単体ではなく **列挙と FS 呼び出しを通した経路**で押さえる。

use super::super::*;
use crate::application::folder_sync::{
    ContentVerdict, SyncChoice, SyncCopy, SyncDirection, SyncMode, SyncOptions, SyncOverrides,
    SyncPlan, SyncScan,
};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::domain::virtual_path::VirtualPath;
use crate::tests::mocks::{CallLog, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

fn noop_progress(_: ProgressInfo) {}

/// ジョブを単体で（ワーカースレッドを介さず）実行し、書き出された Undo 情報も返す。
fn run_job(job: &dyn FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    run_job_with_cancel(job, &AtomicBool::new(false))
}

fn run_job_with_cancel(
    job: &dyn FileJob,
    token: &AtomicBool,
) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &noop_progress;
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
    let result = job.execute(&ctx);
    (result, ctx.transfer_undo.into_inner())
}

fn file(name: &str, dir: &str, size: u64, mtime_secs: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(dir).join(name),
        FileType::File,
        size,
        Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
        0,
    )
}

fn dir(name: &str, parent: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(parent).join(name),
        FileType::Directory,
        0,
        Some(UNIX_EPOCH + Duration::from_secs(100)),
        0,
    )
}

fn vpath(path: &str) -> VirtualPath {
    VirtualPath::from_physical(PathBuf::from(path))
}

/// 左右を 1 つの FS 上（`C:\src` と `C:\dst`）に置いた走査ジョブ。同一インスタンスなので
/// 実行側はネイティブ転送経路（`copy_items`）を通る。
fn scan_job(fs: &Arc<MockFileSystem>, collected: &Arc<Mutex<SyncScan>>) -> SyncScanJob {
    scan_job_tolerating(fs, collected, Default::default())
}

/// 許容差まで指定した走査ジョブ（#1485）。
fn scan_job_tolerating(
    fs: &Arc<MockFileSystem>,
    collected: &Arc<Mutex<SyncScan>>,
    timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
) -> SyncScanJob {
    SyncScanJob {
        source_root: vpath(r"C:\src"),
        target_root: vpath(r"C:\dst"),
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        collected: collected.clone(),
        timestamp_tolerance,
        compare_content: false,
    }
}

fn scan(fs: &Arc<MockFileSystem>) -> SyncScan {
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let job = scan_job(fs, &collected);
    assert_eq!(job.op_type(), file_op::SYNC_SCAN);
    assert!(run_job(&job).0.is_ok());
    collected.lock().unwrap().clone()
}

fn relatives(scan: &SyncScan, mode: SyncMode) -> (Vec<String>, Vec<String>) {
    let plan = SyncPlan::from_scan(scan, mode);
    (
        plan.copies.into_iter().map(|c| c.relative).collect(),
        plan.deletes.into_iter().map(|d| d.relative).collect(),
    )
}

#[test]
fn sync_scan_job_walks_both_sides_recursively() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 左右にある `sub` は中へ降り、片側だけの `only-left` / `only-right` は 1 件で扱う。
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            dir("sub", r"C:\src"),
            dir("only-left", r"C:\src"),
            file("same.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![
            dir("sub", r"C:\dst"),
            dir("only-right", r"C:\dst"),
            file("same.txt", r"C:\dst", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("deep.txt", r"C:\src\sub", 10, 300)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst\sub"),
        vec![file("deep.txt", r"C:\dst\sub", 10, 100)],
    );

    let scan = scan(&fs);
    // 同一の `same.txt` は差分に出ない。深い階層の差分は相対パスで積み上がる。
    assert_eq!(
        relatives(&scan, SyncMode::Mirror),
        (
            vec!["only-left".to_string(), "sub/deep.txt".to_string()],
            vec!["only-right".to_string()]
        )
    );
    // 片側だけのディレクトリの中は列挙しない（丸ごと運ぶ / 丸ごと消すため）。
    assert!(
        !fs.get_calls()
            .contains(&CallLog::ListDirectory(PathBuf::from(r"C:\src\only-left"))),
    );
}

/// ジョブが持つ許容差が**差分そのもの**を決める（#1485）。
///
/// `SyncScanJob` は値を受け取って `classify_level` へ渡すだけの中間層で、渡し先を
/// `Default::default()` に書き換えても他のテストは 1 件も落ちない——ここは「表示が変わる」
/// ではなく**同期の対象件数が変わる**経路なので、実際に運ばれる項目で押さえる。
#[test]
fn the_scan_jobs_tolerance_decides_what_counts_as_a_difference() {
    use crate::domain::timestamp_tolerance::TimestampTolerance;

    let fs = Arc::new(MockFileSystem::new(vec![]));
    // 1 秒だけ左が新しい同名・同サイズのファイル。
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("a.txt", r"C:\src", 10, 101)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("a.txt", r"C:\dst", 10, 100)],
    );

    let run = |tolerance| {
        let collected = Arc::new(Mutex::new(SyncScan::default()));
        let job = scan_job_tolerating(&fs, &collected, tolerance);
        assert!(run_job(&job).0.is_ok());
        collected.lock().unwrap().clone()
    };

    // 既定（2 秒）では差分にならない。
    assert!(
        run(TimestampTolerance::default()).entries.is_empty(),
        "既定の許容差で 1 秒差が差分になった"
    );
    // 厳密にすると同じ 1 秒差が「新しい」＝コピー対象になる。
    let strict = run(TimestampTolerance::STRICT);
    assert_eq!(
        relatives(&strict, SyncMode::Update),
        (vec!["a.txt".to_string()], vec![])
    );
    assert!(strict.entries[0].diff.newer);
}

#[test]
fn sync_scan_job_skips_branches_that_cannot_be_listed() {
    // 右の枝が読めないとき、その中身を「左にしか無い」とみなすと、逆にミラーが
    // 右の実体を消しにかかる。両側が読めた枝だけを差分にする。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![dir("sub", r"C:\src")]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![dir("sub", r"C:\dst")]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("a.txt", r"C:\src\sub", 10, 100)],
    );
    // `C:\dst\sub` は listing 未登録＝列挙エラー。

    let scan = scan(&fs);
    assert!(scan.entries.is_empty());
}

#[test]
fn sync_scan_job_fails_when_a_root_cannot_be_listed() {
    // 起点が読めないのは「差分ゼロ」ではなくジョブの失敗。成功扱いにすると、ミラーが
    // 空のプレビューを出して「同期済み」に見えてしまう。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    assert!(run_job(&scan_job(&fs, &collected)).0.is_err());
}

#[test]
fn sync_scan_job_stops_on_cancellation() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let token = AtomicBool::new(true);
    assert!(matches!(
        run_job_with_cancel(&scan_job(&fs, &collected), &token).0,
        Err(AppError::OperationCancelled)
    ));
}

/// 走査 → プレビュー承認 → 実行、を通しで組む。
fn apply_job(fs: &Arc<MockFileSystem>, mode: SyncMode) -> SyncApplyJob {
    SyncApplyJob {
        plan: SyncPlan::from_scan(&scan(fs), mode),
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
    }
}

/// 左に `new.txt` と `sub/deep.txt`、右に `gone.txt` がある構成。
fn mixed_tree() -> Arc<MockFileSystem> {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![dir("sub", r"C:\src"), file("new.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![dir("sub", r"C:\dst"), file("gone.txt", r"C:\dst", 10, 100)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("deep.txt", r"C:\src\sub", 10, 100)],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst\sub"), vec![]);
    fs
}

#[test]
fn sync_apply_job_deletes_before_copying() {
    let fs = mixed_tree();
    let job = apply_job(&fs, SyncMode::Mirror);
    assert_eq!(job.op_type(), file_op::SYNC_APPLY);
    assert!(run_job(&job).0.is_ok());

    // 削除が先。種別違い（右のディレクトリを左の同名ファイルで置き換える）で順序が逆だと、
    // 置いたばかりのファイルを削除が持っていく。
    let ops: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::DeleteItems(_) | CallLog::CopyItems(_, _)))
        .collect();
    assert_eq!(
        ops,
        vec![
            CallLog::DeleteItems(vec![PathBuf::from(r"C:\dst\gone.txt")]),
            // 宛先ごとに 1 回ずつ。`copy_items` は宛先 1 つに複数の元を渡す形のため。
            CallLog::CopyItems(
                vec![PathBuf::from(r"C:\src\new.txt")],
                PathBuf::from(r"C:\dst")
            ),
            CallLog::CopyItems(
                vec![PathBuf::from(r"C:\src\sub\deep.txt")],
                PathBuf::from(r"C:\dst\sub")
            ),
        ]
    );
}

#[test]
fn sync_apply_job_in_update_mode_never_deletes() {
    let fs = mixed_tree();
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "更新モードは右の余剰に触らない"
    );
}

#[test]
fn sync_apply_job_groups_copies_that_share_a_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            file("a.txt", r"C:\src", 10, 100),
            file("b.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());

    // 同じ宛先の 2 件は 1 回の転送にまとまる（1 件ずつ呼ぶと FS 往復が件数分になる）。
    let copies: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::CopyItems(_, _)))
        .collect();
    assert_eq!(
        copies,
        vec![CallLog::CopyItems(
            vec![
                PathBuf::from(r"C:\src\a.txt"),
                PathBuf::from(r"C:\src\b.txt")
            ],
            PathBuf::from(r"C:\dst")
        )]
    );
}

#[test]
fn sync_apply_job_transfers_overwrites_as_preapproved() {
    // 上書きはプレビューで承認済みなので「事前承認済み」として転送する。ここが通常の
    // 解決に戻ると、ローカル FS では OS の上書き確認が出て応答が無いまま同期が止まり、
    // 後続の宛先への転送も実行されない（実機で発生した回帰）。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("upd.txt", r"C:\src", 10, 300)],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("upd.txt", r"C:\dst", 10, 100)],
    );
    assert!(run_job(&apply_job(&fs, SyncMode::Mirror)).0.is_ok());
    assert_eq!(*fs.copy_preapproved.lock().unwrap(), vec![true]);
}

#[test]
fn sync_apply_job_does_not_preapprove_new_copies() {
    // 走査時に宛先が無かった項目はプレビューに「コピー」と出ており、ユーザーはそれを
    // 上書きの承認として見ていない。承認から実行までに別プロセスが同名を作った場合に
    // 無確認で消さないよう、新規コピーは通常の確認経路へ回す。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![file("new.txt", r"C:\src", 10, 100)],
    );
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![]);
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    assert_eq!(*fs.copy_preapproved.lock().unwrap(), vec![false]);
}

#[test]
fn sync_apply_job_separates_overwrites_from_new_copies_in_one_destination() {
    // 同じ宛先に上書きと新規が混ざるときは転送を分ける。まとめてしまうと、事前承認が
    // 新規コピー側の予期せぬ競合にも及ぶ。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\src"),
        vec![
            file("upd.txt", r"C:\src", 10, 300),
            file("new.txt", r"C:\src", 10, 100),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("upd.txt", r"C:\dst", 10, 100)],
    );
    assert!(run_job(&apply_job(&fs, SyncMode::Update)).0.is_ok());
    let mut flags = fs.copy_preapproved.lock().unwrap().clone();
    flags.sort_unstable();
    assert_eq!(
        flags,
        vec![false, true],
        "上書きと新規は別々の転送になるべき"
    );
}

#[test]
fn sync_scan_job_counts_branches_it_could_not_read() {
    // 読めなかった枝を握りつぶすと、差分が他に無いとき「差分はありません」と出て、
    // 走査できなかった部分まで同期済みだと誤解させる。件数として残す。
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![dir("sub", r"C:\src")]);
    fs.set_directory_listing(PathBuf::from(r"C:\dst"), vec![dir("sub", r"C:\dst")]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\src\sub"),
        vec![file("a.txt", r"C:\src\sub", 10, 100)],
    );
    // `C:\dst\sub` は listing 未登録＝列挙エラー。

    let scan = scan(&fs);
    assert!(scan.entries.is_empty());
    assert_eq!(scan.unreadable, 1);
}

#[test]
fn sync_apply_job_reports_no_undo_info() {
    // コピーと削除が混在するため 1 つの逆操作で表せない。Undo 基盤へ載せず、ミラーの削除は
    // ごみ箱からの復元で戻す。中途半端な Undo 情報を載せると履歴の厳密逆順が壊れる。
    let fs = mixed_tree();
    let (result, undo) = run_job(&apply_job(&fs, SyncMode::Mirror));
    assert!(result.is_ok());
    assert!(undo.is_none());
}

#[test]
fn sync_apply_job_sends_deletions_to_the_trash() {
    // ミラーの削除は復元できる必要がある（受け入れ基準）。恒久削除経路へ落ちていないこと。
    let fs = mixed_tree();
    assert!(run_job(&apply_job(&fs, SyncMode::Mirror)).0.is_ok());
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItemsPermanently(_)))
    );
}

#[test]
fn sync_apply_job_propagates_cancellation() {
    let fs = mixed_tree();
    let token = AtomicBool::new(true);
    let job = apply_job(&fs, SyncMode::Mirror);
    assert!(matches!(
        run_job_with_cancel(&job, &token).0,
        Err(AppError::OperationCancelled)
    ));
}

#[test]
fn sync_apply_job_reports_progress_as_a_running_total() {
    // 各 `copy_items` は自分の分を 0 から数える。そのまま流すと宛先が変わるたびに件数バーが
    // 巻き戻るため、ジョブ全体の通し番号へ直していることを押さえる。
    let fs = mixed_tree();
    let job = apply_job(&fs, SyncMode::Mirror);
    let seen: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let record = |info: ProgressInfo| {
        seen.lock()
            .unwrap()
            .push((info.total_items, info.processed_items));
    };
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
    let ui = crate::domain::job_ui::NoopJobUiDelegate;
    let token = AtomicBool::new(false);
    let ctx = JobContext {
        job_id: JobId::from_raw(0),
        progress,
        cancellation_token: &token,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    assert!(job.execute(&ctx).is_ok());
    let seen = seen.lock().unwrap();
    assert!(
        !seen.is_empty(),
        "進捗が 1 度も流れないとキャンセルできない"
    );
    // 分母はプラン全体（削除 1 + コピー 2）で固定。通し番号は単調増加。
    assert!(seen.iter().all(|(total, _)| *total == 3));
    assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1));
}

#[test]
fn sync_apply_job_is_not_submitted_when_nothing_differs() {
    // 差分ゼロでジョブを起こすと、何も起きない進捗ダイアログだけが出る。
    let manager = JobManager::new(Arc::new(
        crate::tests::mocks::CapturingFileOperationNotifier::new(),
    ));
    let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
    assert!(
        manager
            .request_sync_apply(
                SyncPlan::default(),
                fs.clone(),
                fs,
                None,
                Default::default()
            )
            .is_none()
    );
}

/// 走査ジョブは他のファイル操作をブロックしない（読み取りのみ）。
#[test]
fn sync_scan_runs_on_the_concurrent_lane_and_apply_on_the_exclusive_one() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    assert_eq!(scan_job(&fs, &collected).lane(), JobLane::Concurrent);
    assert_eq!(
        SyncApplyJob {
            plan: SyncPlan::default(),
            source_fs: fs.clone(),
            target_fs: fs.clone(),
            hwnd: None,
            timestamp_tolerance: Default::default(),
        }
        .lane(),
        JobLane::Exclusive
    );
}

// ---- #1383: 内容比較・右→左コピー ----

/// 実ファイル（tempdir）で左右を組み、内容比較の有無を選べる走査。
fn local_scan(left: &std::path::Path, right: &std::path::Path, compare_content: bool) -> SyncScan {
    let fs: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let job = SyncScanJob {
        source_root: VirtualPath::from_physical(left.to_path_buf()),
        target_root: VirtualPath::from_physical(right.to_path_buf()),
        source_fs: fs.clone(),
        target_fs: fs,
        collected: collected.clone(),
        timestamp_tolerance: Default::default(),
        compare_content,
    };
    assert!(run_job(&job).0.is_ok());
    collected.lock().unwrap().clone()
}

/// `dir` に `name` を書き、更新日時を UNIX_EPOCH + `mtime_secs` へ揃える。
fn write_with_mtime(dir: &std::path::Path, name: &str, data: &[u8], mtime_secs: u64) {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(UNIX_EPOCH + Duration::from_secs(mtime_secs))
        .unwrap();
}

fn local_sides() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    (root, left, right)
}

#[test]
fn scan_with_content_finds_same_size_same_date_different_content() {
    let (_root, left, right) = local_sides();
    write_with_mtime(&left, "a.txt", b"aaaa", 1_000_000);
    write_with_mtime(&right, "a.txt", b"bbbb", 1_000_000);

    let with = local_scan(&left, &right, true);
    assert_eq!(with.entries.len(), 1);
    assert_eq!(with.entries[0].content, ContentVerdict::Differs);
    assert!(with.compared_content);

    // 対照: 内容を比べなければ日付もサイズも同じなので差分に出ない。
    assert!(local_scan(&left, &right, false).entries.is_empty());
}

#[test]
fn scan_with_content_drops_equal_content_with_different_dates() {
    let (_root, left, right) = local_sides();
    write_with_mtime(&left, "a.txt", b"same", 1_000_010);
    write_with_mtime(&right, "a.txt", b"same", 1_000_000);

    assert!(local_scan(&left, &right, true).entries.is_empty());
    let without = local_scan(&left, &right, false);
    assert_eq!(without.entries.len(), 1);
    assert!(without.entries[0].diff.newer);
}

/// 左の `sub` と組になった右の `sub` がジャンクションなら、走査はリンク先へ降りない（#2732）。
///
/// 降りると、リンク先（同期先の外）にしか無い `b.txt` がミラーの削除に、左の `a.txt` が
/// リンク先へのコピーに並ぶ。ローカル FS がジャンクションを `Directory` + reparse 属性で
/// 返すことは本物のリンクでしか確かめられないので、モックでなく実 FS で押さえる。
/// 落ちる条件: `classify_level` の両側ディレクトリの分岐で右の reparse を見ない。
#[test]
fn sync_scan_does_not_walk_into_a_target_junction() {
    use crate::tests::links::make_junction;
    let (root, left, right) = local_sides();
    std::fs::create_dir(left.join("sub")).unwrap();
    write_with_mtime(&left.join("sub"), "a.txt", b"aaaa", 1_000_000);
    let outside = root.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    write_with_mtime(&outside, "b.txt", b"bbbb", 1_000_000);
    make_junction(&right.join("sub"), &outside);

    let scan = local_scan(&left, &right, false);
    assert!(scan.entries.is_empty(), "{:?}", scan.entries);
    assert_eq!(scan.skipped_links, 1);
    let plan = SyncPlan::from_scan(&scan, SyncMode::Mirror);
    assert!(plan.is_empty(), "{plan:?}");
}

#[test]
fn apply_reverse_copy_writes_into_the_source_side() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    fs.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("only-right.txt", r"C:\dst", 10, 100)],
    );
    let scan = scan(&fs);
    assert_eq!(scan.entries.len(), 1);
    let mut overrides = SyncOverrides::default();
    overrides.set(&scan.entries[0], SyncChoice::Reverse);
    let plan = SyncPlan::build(&scan, SyncMode::Update, SyncOptions::default(), &overrides);
    assert_eq!(plan.copies.len(), 1);
    assert_eq!(plan.copies[0].direction, SyncDirection::ToSource);

    let job = SyncApplyJob {
        plan,
        source_fs: fs.clone(),
        target_fs: fs.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
    };
    assert!(run_job(&job).0.is_ok());

    let ops: Vec<CallLog> = fs
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::DeleteItems(_) | CallLog::CopyItems(_, _)))
        .collect();
    // 右の項目が左の親へ届き、右は削除されない。
    assert_eq!(
        ops,
        vec![CallLog::CopyItems(
            vec![PathBuf::from(r"C:\dst\only-right.txt")],
            PathBuf::from(r"C:\src")
        )]
    );
}

/// 右→左のグループは**右の FS から読み、左の FS へ書く**（#1383）。
///
/// 上のテストは左右に同じモックを渡すので、FS の組を入れ替えなくても緑のまま。左右を別
/// インスタンスにすると `use_native_transfer` が偽になり、ストリーミング経路（ローカル×
/// クラウド等と同じ）を通る。落ちる条件: ToSource のグループで `(from_fs, to_fs)` を
/// 入れ替えない（右のパスを左の FS で開く）。
#[test]
fn apply_reverse_copy_reads_the_target_fs_and_writes_the_source_fs() {
    let left = Arc::new(MockFileSystem::new(vec![]));
    let right = Arc::new(MockFileSystem::new(vec![]));
    left.set_directory_listing(PathBuf::from(r"C:\src"), vec![]);
    right.set_directory_listing(
        PathBuf::from(r"C:\dst"),
        vec![file("only-right.txt", r"C:\dst", 10, 100)],
    );
    let right_file = PathBuf::from(r"C:\dst\only-right.txt");
    right.set_read_data(right_file.clone(), b"0123456789".to_vec());

    let collected = Arc::new(Mutex::new(SyncScan::default()));
    let scan_job = SyncScanJob {
        source_root: vpath(r"C:\src"),
        target_root: vpath(r"C:\dst"),
        source_fs: left.clone(),
        target_fs: right.clone(),
        collected: collected.clone(),
        timestamp_tolerance: Default::default(),
        compare_content: false,
    };
    assert!(run_job(&scan_job).0.is_ok());
    let scan = collected.lock().unwrap().clone();
    let mut overrides = SyncOverrides::default();
    overrides.set(&scan.entries[0], SyncChoice::Reverse);
    let job = SyncApplyJob {
        plan: SyncPlan::build(&scan, SyncMode::Update, SyncOptions::default(), &overrides),
        source_fs: left.clone(),
        target_fs: right.clone(),
        hwnd: None,
        timestamp_tolerance: Default::default(),
    };
    assert!(run_job(&job).0.is_ok());

    let read_from = |fs: &MockFileSystem| {
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenRead(p) if p == &right_file))
    };
    assert!(read_from(&right), "右の版は右の FS から読むべき");
    assert!(!read_from(&left), "右のパスを左の FS で開いてはならない");
    let writes = |fs: &MockFileSystem| {
        fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CreateFile(..) | CallLog::OpenWrite(..)))
    };
    assert!(writes(&left), "左の FS へ書くべき");
    assert!(!writes(&right), "右の FS へは書かない");
}

#[test]
fn group_by_dest_separates_directions() {
    let copy = |direction| SyncCopy {
        source: vpath(r"C:\a\x.txt"),
        dest_dir: vpath(r"C:\b"),
        relative: "x.txt".to_string(),
        is_dir: false,
        size: 1,
        overwrite: false,
        direction,
    };
    let copies = vec![
        copy(SyncDirection::ToTarget),
        copy(SyncDirection::ToSource),
        copy(SyncDirection::ToTarget),
    ];
    let groups = crate::application::job_manager::jobs::group_by_dest(&copies);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].2, SyncDirection::ToTarget);
    assert_eq!(groups[0].3.len(), 2);
    assert_eq!(groups[1].2, SyncDirection::ToSource);
    assert_eq!(groups[1].3.len(), 1);
}
