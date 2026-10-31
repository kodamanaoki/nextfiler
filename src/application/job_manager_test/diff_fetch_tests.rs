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
        digest: None,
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
        purpose: FetchPurpose::Diff,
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
        purpose: FetchPurpose::Diff,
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
        purpose: FetchPurpose::Diff,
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
    let job = DiffFetchJob {
        targets: vec![],
        purpose: FetchPurpose::Diff,
    };
    assert_eq!(job.op_type(), file_op::FETCH_FOR_DIFF);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FETCH_FOR_DIFF),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

/// 編集用の取得（#1458）は、一時ファイルを読み取り専用にせず、書き出した内容の SHA-256 を
/// `digest` へ返す。読み取り専用にする（差分用の後処理が漏れる）／digest を取らない実装だと落ちる。
/// 複数チャンクにまたがる大きさにして、ハッシュ更新がチャンクごとに積み上がることも見る。
#[test]
fn edit_fetch_is_writable_and_records_digest() {
    use sha2::{Digest as _, Sha256};
    use std::sync::OnceLock;

    let temp = tempfile::tempdir().unwrap();
    let content: Vec<u8> = (0..700 * 1024).map(|i| (i % 251) as u8).collect();
    let src = write(temp.path(), "doc.bin", &content);
    let dest = temp.path().join("session").join("doc.bin");
    let digest = Arc::new(OnceLock::new());
    let mut fetch = target(src, dest.clone(), content.len() as u64);
    fetch.digest = Some(digest.clone());
    let job = DiffFetchJob {
        targets: vec![fetch],
        purpose: FetchPurpose::Edit,
    };
    assert_eq!(job.op_type(), file_op::FETCH_FOR_EDIT);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FETCH_FOR_EDIT),
        file_op::CompletionRoute::GenericNoRefresh
    );

    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(std::fs::read(&dest).unwrap(), content);
    assert!(
        !std::fs::metadata(&dest).unwrap().permissions().readonly(),
        "編集用は読み取り専用にしない"
    );
    let expected: [u8; 32] = Sha256::digest(&content).into();
    assert_eq!(digest.get(), Some(&expected), "内容の SHA-256 が返ること");
}

/// 編集の書き戻し（#1458）は、**取得に使った項目のパスそのもの**へ写しの内容を書く。
/// 宛先を「フォルダー＋名前」で組み直す実装（転送への回り道）だと、Google Drive の同名
/// ファイルで別の実体へ書く（PR#2568 レビュー P1）——書いた先が項目のパスでなければ落ちる。
/// 完了で一覧を読み直す（`Generic`）ことも見る。
#[test]
fn edit_write_back_writes_to_the_item_path_itself() {
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;

    let temp = tempfile::tempdir().unwrap();
    let content: Vec<u8> = (0..300 * 1024).map(|i| (i % 253) as u8).collect();
    let snapshot = write(temp.path(), "edit.txt", &content);
    let remote = Arc::new(MockFileSystem::new(vec![]));
    let item = PathBuf::from("gdrive://FILE_B");
    let job = EditWriteBackJob {
        source: snapshot,
        dest_fs: remote.clone(),
        dest_path: item.clone(),
        name: "edit.txt".to_string(),
    };
    assert_eq!(job.op_type(), file_op::EDIT_WRITE_BACK);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::EDIT_WRITE_BACK),
        file_op::CompletionRoute::Generic
    );

    let token = AtomicBool::new(false);
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| seen.lock().unwrap().push(info);
        let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &record;
        let ui = crate::domain::job_ui::NoopJobUiDelegate;
        let ctx = JobContext {
            job_id: JobId::from_raw(0),
            progress,
            cancellation_token: &token,
            ui: &ui,
            archive_password: None,
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        job.execute(&ctx)
    };
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(remote.get_write_data(&item), Some(content.clone()));
    let writes: Vec<_> = remote
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::OpenWrite(..)))
        .collect();
    assert_eq!(
        writes,
        vec![CallLog::OpenWrite(item, Some(content.len() as u64))],
        "項目のパスへ 1 回だけ書くべき"
    );
    let last = seen.into_inner().unwrap().pop().unwrap();
    assert_eq!(
        (last.processed_items, last.processed_bytes),
        (1, content.len() as u64)
    );
}

/// 開く用の取得（#2880）は、差分用と同じく読み取り専用にし、専用の op 種別で通知する。
/// 読み取り専用にしない（Edit と同じ後処理）／op 種別を取り違える実装だと落ちる。
#[test]
fn open_fetch_marks_the_copy_read_only_and_reports_its_own_op_type() {
    let temp = tempfile::tempdir().unwrap();
    let content = b"open me".to_vec();
    let src = write(temp.path(), "doc.txt", &content);
    let dest = temp.path().join("session").join("doc.txt");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), content.len() as u64)],
        purpose: FetchPurpose::Open,
    };
    assert_eq!(job.op_type(), file_op::FETCH_FOR_OPEN);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert_eq!(
        file_op::completion_route(file_op::FETCH_FOR_OPEN),
        file_op::CompletionRoute::GenericNoRefresh
    );

    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(std::fs::read(&dest).unwrap(), content);
    assert!(
        std::fs::metadata(&dest).unwrap().permissions().readonly(),
        "開く用は読み取り専用にする"
    );
}

/// 開く用の取得（#2896）は、取得元が答えるゾーンでコピーに Mark of the Web を付け、そのうえで
/// 読み取り専用にする。マークを付けない／読み取り専用の後に書こうとして失敗する実装だと落ちる。
/// 取得元はローカル FS なので、答えるのは取得元ファイル自身のマーク。
#[test]
fn open_fetch_marks_the_copy_before_making_it_read_only() {
    use crate::domain::zone_identifier::ZoneId;

    let temp = tempfile::tempdir().unwrap();
    let src = write(temp.path(), "setup.bat", b"@echo off");
    crate::infrastructure::zone_identifier::write(&src, ZoneId::Internet).unwrap();
    let dest = temp.path().join("session").join("setup.bat");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), 9)],
        purpose: FetchPurpose::Open,
    };

    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");

    assert_eq!(
        crate::infrastructure::zone_identifier::read(&dest),
        Some(ZoneId::Internet)
    );
    assert!(std::fs::metadata(&dest).unwrap().permissions().readonly());
}

/// 取得元がゾーンを答えない（`None`）ときは、開く用でもマークを付けない（#2896）。
#[test]
fn open_fetch_leaves_no_mark_when_the_source_has_no_zone() {
    let temp = tempfile::tempdir().unwrap();
    let src = write(temp.path(), "notes.txt", b"plain");
    let dest = temp.path().join("session").join("notes.txt");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), 5)],
        purpose: FetchPurpose::Open,
    };

    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(crate::infrastructure::zone_identifier::read(&dest), None);
}

/// マークを書けないときに、コピーを掴んだまま書けなくする取得元（#2896）。ゾーンを尋ねられた
/// 時点（コピーは書き終わり、マークはまだ）で宛先のストリームを書き込み共有なしで開いて
/// 持ち続ける。削除の共有だけは許すので、ジョブの後始末（コピーの削除）は通る。
struct MarkBlockingFs {
    inner: LocalFileSystem,
    dest: PathBuf,
    holder: Mutex<Option<std::fs::File>>,
}

impl FileSystem for MarkBlockingFs {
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

    fn get_item(&self, path: &Path) -> Result<crate::domain::file_system::FileItem, AppError> {
        self.inner.get_item(path)
    }

    fn open_read(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.inner.open_read(path)
    }

    fn fetched_copy_zone(&self, _path: &Path) -> Option<crate::domain::zone_identifier::ZoneId> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_DELETE: u32 = 0x4;
        let stream = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(format!("{}:Zone.Identifier", self.dest.display()))
            .expect("hold the stream of the copy");
        *self.holder.lock().unwrap() = Some(stream);
        Some(crate::domain::zone_identifier::ZoneId::Internet)
    }
}

/// マークを書けなければ、開く用の取得は失敗し、コピーを残さない（#2896）。マークの無い
/// コピーで「警告なしに起動する」状態へ黙って戻らないための契約——書き込みの失敗を握り潰す
/// （`let _ =`）／失敗しても消さない実装だと落ちる。
#[test]
fn open_fetch_fails_and_removes_the_copy_when_the_mark_cannot_be_written() {
    let temp = tempfile::tempdir().unwrap();
    let src = write(temp.path(), "setup.bat", b"@echo off");
    let dest = temp.path().join("session").join("setup.bat");
    let fs = Arc::new(MarkBlockingFs {
        inner: LocalFileSystem::new(),
        dest: dest.clone(),
        holder: Mutex::new(None),
    });
    let mut fetch = target(src, dest.clone(), 9);
    fetch.fs = fs.clone();
    let job = DiffFetchJob {
        targets: vec![fetch],
        purpose: FetchPurpose::Open,
    };

    let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_err(), "マークを書けないのに取得が成功した");
    // 削除は掴んでいるハンドルが閉じた時点で確定する。
    drop(fs.holder.lock().unwrap().take());
    assert!(!dest.exists(), "マークの無いコピーが残った");
}

/// 差分用・編集用のコピーには、取得元にマークがあっても付けない（#2896）。ツールは実行せず、
/// 編集用は Office の保護ビューが編集を止める。用途の判定が漏れると落ちる。
#[test]
fn diff_and_edit_fetches_are_not_marked() {
    use crate::domain::zone_identifier::ZoneId;

    for purpose in [FetchPurpose::Diff, FetchPurpose::Edit] {
        let temp = tempfile::tempdir().unwrap();
        let src = write(temp.path(), "doc.txt", b"text");
        crate::infrastructure::zone_identifier::write(&src, ZoneId::Internet).unwrap();
        let dest = temp.path().join("session").join("doc.txt");
        let job = DiffFetchJob {
            targets: vec![target(src, dest.clone(), 4)],
            purpose,
        };

        let (result, _) = run(&job, &AtomicBool::new(false), &|_| {});
        assert!(result.is_ok(), "{purpose:?}: {result:?}");
        assert_eq!(
            crate::infrastructure::zone_identifier::read(&dest),
            None,
            "{purpose:?} のコピーにマークが付いた"
        );
    }
}

/// 開く用は一覧のサイズを持たない経路があり `size: 0` で来る。進捗の総量は取得元の
/// `get_item` から取る。引かないと総量が 0 のままで落ちる。
#[test]
fn open_fetch_takes_the_total_from_get_item_when_the_size_is_unknown() {
    let temp = tempfile::tempdir().unwrap();
    let content = vec![7u8; 300 * 1024];
    let src = write(temp.path(), "big.bin", &content);
    let dest = temp.path().join("session").join("big.bin");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), 0)],
        purpose: FetchPurpose::Open,
    };

    let (result, seen) = run(&job, &AtomicBool::new(false), &|_| {});
    assert!(result.is_ok(), "{result:?}");

    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|p| p.total_bytes == content.len() as u64),
        "総量は get_item のサイズ: {:?}",
        seen.iter().map(|p| p.total_bytes).collect::<Vec<_>>()
    );
    assert_eq!(seen.last().unwrap().processed_bytes, content.len() as u64);
}
