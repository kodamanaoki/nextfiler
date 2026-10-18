//! フォルダー比較マークの内容比較ジョブ（#1349）。
//!
//! `application::folder_compare` のユニットテストは「記録済みの結果をどう使うか」を押さえて
//! いるので、ここは**ジョブとしての振る舞い**——段階比較（先頭一致→全体一致）の分岐、
//! 読めない組の扱い、キャンセル、進捗——を実ファイル（tempdir）で見る。
//! `DuplicateScanJob` と違い組はサイズ群へまとめず 1 組ずつ完結するため、モックの呼び出し
//! ログではなく実際の判定結果で確かめる。

use super::super::*;
use crate::application::folder_compare::{ContentComparePair, ContentCompareResult};
use crate::domain::file_system::ProgressInfo;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

/// 第 1 段（先頭ハッシュ）で読む先頭バイト数。`DuplicateScanJob` と同じ定数。
const PARTIAL_HASH_BYTES: u64 = crate::application::duplicate_finder::PARTIAL_HASH_BYTES;

/// `dir` の下に `name` で `data` を書き、パスを返す。
fn write_file(dir: &std::path::Path, name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, data).expect("テストファイルを書けること");
    path
}

/// 自ペイン側・逆ペイン側それぞれの作業フォルダーを用意する。
fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("temp dir");
    let own = root.path().join("own");
    let other = root.path().join("other");
    std::fs::create_dir(&own).unwrap();
    std::fs::create_dir(&other).unwrap();
    (root, own, other)
}

fn pair(
    name: &str,
    own_path: std::path::PathBuf,
    other_path: std::path::PathBuf,
    size: u64,
) -> ContentComparePair {
    ContentComparePair {
        name: name.to_string(),
        own_path,
        other_path,
        size,
    }
}

fn compare_job(
    pairs: Vec<ContentComparePair>,
    collected: &Arc<Mutex<ContentCompareResult>>,
) -> ContentCompareJob {
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    ContentCompareJob {
        pairs,
        own_fs: fs.clone(),
        other_fs: fs,
        collected: collected.clone(),
    }
}

/// ジョブを単体で（ワーカースレッドを介さず）実行する。集めた進捗も返す。
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            seen.lock().unwrap().push(info);
        };
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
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
    };
    (result, seen.into_inner().unwrap())
}

/// 内容が一致する組は `equal` に入る（受け入れ基準 1）。
#[test]
fn equal_contents_are_reported() {
    let (_root, own, other) = setup();
    let own_path = write_file(&own, "a.txt", b"same content");
    let other_path = write_file(&other, "a.txt", b"same content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair(
            "a.txt",
            own_path,
            other_path,
            "same content".len() as u64,
        )],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.equal, vec![own.join("a.txt")]);
    assert!(result.unreadable.is_empty());
}

/// 先頭（[`PARTIAL_HASH_BYTES`]）より大きく、先頭は同一・末尾だけ違う組は `equal` に入らない
/// ——「先頭一致＝全体一致」と早合点する実装を落とす。
#[test]
fn same_head_different_tail_is_not_equal() {
    let (_root, own, other) = setup();
    let size = (PARTIAL_HASH_BYTES + 1024) as usize;
    let mut own_data = vec![0xABu8; size];
    let mut other_data = own_data.clone();
    // 末尾 1 バイトだけ違える（先頭は完全に同一）。
    *own_data.last_mut().unwrap() = 1;
    *other_data.last_mut().unwrap() = 2;

    let own_path = write_file(&own, "big.bin", &own_data);
    let other_path = write_file(&other, "big.bin", &other_data);

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair("big.bin", own_path, other_path, size as u64)],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert!(
        result.equal.is_empty(),
        "先頭が同じだけの組を一致と報告している: {result:?}"
    );
    assert!(result.unreadable.is_empty());
}

/// 64 KiB 未満（先頭ハッシュがそのまま全体ハッシュになる）の組は、全体を読み直さずに
/// 読み切り判定だけで確定する——同一なら一致、内容が違えば不一致。
#[test]
fn small_files_decided_without_whole_pass() {
    let (_root, own, other) = setup();

    let own_equal = write_file(&own, "equal.txt", b"small");
    let other_equal = write_file(&other, "equal.txt", b"small");
    let own_diff = write_file(&own, "diff.txt", b"aaaaa");
    let other_diff = write_file(&other, "diff.txt", b"bbbbb");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("equal.txt", own_equal, other_equal, 5),
            pair("diff.txt", own_diff, other_diff, 5),
        ],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.equal, vec![own.join("equal.txt")]);
    assert!(result.unreadable.is_empty());
}

/// 片側が存在しないパス（読めない組）は `unreadable` へ数えられ、`equal` には入らない。
/// 他の組の判定は続く（1 件の失敗でバッチを捨てない）。
#[test]
fn unreadable_pair_is_counted_and_not_equal() {
    let (_root, own, other) = setup();

    let own_missing = own.join("missing.txt");
    let other_missing = other.join("missing.txt");
    let own_ok = write_file(&own, "ok.txt", b"content");
    let other_ok = write_file(&other, "ok.txt", b"content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("missing.txt", own_missing, other_missing, 10),
            pair("ok.txt", own_ok, other_ok, "content".len() as u64),
        ],
        &collected,
    );
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let result = collected.lock().unwrap().clone();
    assert_eq!(result.unreadable.len(), 1);
    assert_eq!(result.equal, vec![own.join("ok.txt")]);
}

/// 事前にキャンセルトークンを立てると `Err(OperationCancelled)` を返し、`collected` は
/// 既定のまま——途中結果をマークに使わせない。
#[test]
fn cancelled_job_writes_nothing() {
    let (_root, own, other) = setup();
    let own_path = write_file(&own, "a.txt", b"same content");
    let other_path = write_file(&other, "a.txt", b"same content");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![pair(
            "a.txt",
            own_path,
            other_path,
            "same content".len() as u64,
        )],
        &collected,
    );
    let (result, _seen) = run(&job, &AtomicBool::new(true));
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(*collected.lock().unwrap(), ContentCompareResult::default());
}

/// `op_type` / `lane` と、完了経路が `FIND_DUPLICATES` と同じ分類であること。
#[test]
fn op_type_and_lane() {
    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(vec![], &collected);
    assert_eq!(job.op_type(), file_op::COMPARE_CONTENT);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::COMPARE_CONTENT),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

/// 進捗の `processed_bytes` は `total_bytes` を超えず、完了時には総量へ届く
/// （読めない組があっても最後に帳尻を合わせる）。
#[test]
fn progress_never_exceeds_total_and_reaches_it_at_the_end() {
    let (_root, own, other) = setup();
    let size = (PARTIAL_HASH_BYTES + 100) as usize;
    let own_big = write_file(&own, "big.bin", &vec![0x11u8; size]);
    let other_big = write_file(&other, "big.bin", &vec![0x11u8; size]);
    let own_small = write_file(&own, "small.txt", b"hello");
    let other_small = write_file(&other, "small.txt", b"hello");
    let own_missing = own.join("missing.bin");
    let other_missing = other.join("missing.bin");

    let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
    let job = compare_job(
        vec![
            pair("big.bin", own_big, other_big, size as u64),
            pair("small.txt", own_small, other_small, 5),
            pair("missing.bin", own_missing, other_missing, 42),
        ],
        &collected,
    );
    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "進捗が総量を超えている: {seen:?}"
    );
    let last = seen.last().expect("少なくとも 1 回は報告される");
    assert_eq!(
        last.processed_bytes, last.total_bytes,
        "完了時に総量へ届いていない"
    );
    assert_eq!(last.processed_items, last.total_items);
}
