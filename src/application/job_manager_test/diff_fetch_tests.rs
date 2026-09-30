//! 差分ツール用の取得ジョブ（#1382）。
//!
//! 出所 FS は実ファイル（`LocalFileSystem` + tempdir）で代用する。ジョブが見るのは
//! `open_read` だけなので、リモートかどうかは振る舞いに影響しない。

use super::super::*;
use crate::domain::file_system::ProgressInfo;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn target(src: PathBuf, dest: PathBuf, size: u64) -> DiffFetchTarget {
    DiffFetchTarget {
        fs: Arc::new(LocalFileSystem::new()),
        name: src.file_name().unwrap().to_string_lossy().into_owned(),
        path: src,
        size,
        dest,
    }
}

/// ジョブを単体で実行する。`on_progress` は進捗が届くたびに呼ばれる（途中キャンセルに使う）。
fn run(
    job: &DiffFetchJob,
    token: &AtomicBool,
    on_progress: &(dyn Fn(&ProgressInfo) + Sync),
) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            on_progress(&info);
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

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    path
}

/// 左右を別々のサブディレクトリへ書き、読み取り専用にする。同名でも潰し合わない。
#[test]
fn diff_fetch_writes_both_sides_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let src_a = temp.path().join("a");
    let src_b = temp.path().join("b");
    std::fs::create_dir_all(&src_a).unwrap();
    std::fs::create_dir_all(&src_b).unwrap();
    let left_src = write(&src_a, "same.txt", b"left");
    let right_src = write(&src_b, "same.txt", b"right side");
    let session = temp.path().join("session");
    let left_dest = session.join("left").join("same.txt");
    let right_dest = session.join("right").join("same.txt");

    let job = DiffFetchJob {
        targets: vec![
            target(left_src, left_dest.clone(), 4),
            target(right_src, right_dest.clone(), 10),
        ],
    };
    let (result, progress) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(std::fs::read(&left_dest).unwrap(), b"left");
    assert_eq!(std::fs::read(&right_dest).unwrap(), b"right side");
    for dest in [&left_dest, &right_dest] {
        assert!(
            std::fs::metadata(dest).unwrap().permissions().readonly(),
            "{dest:?} は読み取り専用であること（編集が黙って捨てられないように）"
        );
    }
    let last = progress.last().expect("進捗が届くこと");
    assert_eq!(last.total_bytes, 14);
    assert_eq!(last.processed_bytes, 14);

    crate::infrastructure::diff_temp::remove_session(&session).unwrap();
}

/// 読めない出所があればジョブは失敗し、書き出し先を残さない。
#[test]
fn diff_fetch_unreadable_source_fails_without_leftover() {
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("session").join("left").join("gone.txt");
    let job = DiffFetchJob {
        targets: vec![target(temp.path().join("gone.txt"), dest.clone(), 1)],
    };
    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_err());
    assert!(!dest.exists());
}

/// 途中でキャンセルされたら `OperationCancelled` で終わり、書きかけを消す。
#[test]
fn diff_fetch_cancel_midway_removes_partial_file() {
    let temp = tempfile::tempdir().unwrap();
    // 読み書きの 1 回分（256 KiB）を超える大きさにして、途中で止められるようにする。
    let big = vec![7u8; 700 * 1024];
    let src = write(temp.path(), "big.bin", &big);
    let dest = temp.path().join("session").join("right").join("big.bin");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), big.len() as u64)],
    };
    let token = AtomicBool::new(false);
    // 最初のチャンクを書いた報告でキャンセルする。
    let (result, _) = run(&job, &token, &|info| {
        if info.processed_bytes > 0 {
            token.store(true, Ordering::Relaxed);
        }
    });
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!dest.exists(), "書きかけのファイルが残っている");
}

/// 何も変えないので再列挙しない汎用経路（進捗ダイアログとキャンセルは使う）。
#[test]
fn diff_fetch_is_a_generic_no_refresh_concurrent_job() {
    let job = DiffFetchJob { targets: vec![] };
    assert_eq!(job.op_type(), file_op::FETCH_FOR_DIFF);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FETCH_FOR_DIFF),
        file_op::CompletionRoute::GenericNoRefresh
    );
}
