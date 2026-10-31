//! Fetch job for the diff tool (#1382).
//!
//! The source FS is substituted with real files (`LocalFileSystem` + tempdir). The job looks only
//! at `open_read`, so whether it is remote does not affect the behavior.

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

/// Runs the job on its own. `on_progress` is called each time progress arrives (used for
/// canceling midway).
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

/// Writes left and right into separate subdirectories and makes them read-only. Same-named files do
/// not clobber each other.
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
            "{dest:?} must be read-only (so that edits are not silently discarded)"
        );
    }
    let last = progress.last().expect("progress must arrive");
    assert_eq!(last.total_bytes, 14);
    assert_eq!(last.processed_bytes, 14);

    crate::infrastructure::diff_temp::remove_session(&session).unwrap();
}

/// If there is an unreadable source, the job fails and leaves no output destination behind.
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

/// If canceled midway, it ends with `OperationCancelled` and removes the partially written file.
#[test]
fn diff_fetch_cancel_midway_removes_partial_file() {
    let temp = tempfile::tempdir().unwrap();
    // Make it larger than one read/write unit (256 KiB) so that it can be stopped midway.
    let big = vec![7u8; 700 * 1024];
    let src = write(temp.path(), "big.bin", &big);
    let dest = temp.path().join("session").join("right").join("big.bin");
    let job = DiffFetchJob {
        targets: vec![target(src, dest.clone(), big.len() as u64)],
        purpose: FetchPurpose::Diff,
    };
    let token = AtomicBool::new(false);
    // Cancel on the report of the first chunk being written.
    let (result, _) = run(&job, &token, &|info| {
        if info.processed_bytes > 0 {
            token.store(true, Ordering::Relaxed);
        }
    });
    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert!(!dest.exists(), "a partially written file remains");
}

/// A generic route that does not re-enumerate because it changes nothing (it does use the progress
/// dialog and cancellation).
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

/// The fetch for editing (#1458) does not make the temporary file read-only, and returns the SHA-256
/// of the written contents to `digest`. Fails on an implementation that makes it read-only (the
/// diff's post-processing leaks in) or that does not take a digest. The size spans multiple chunks
/// so that the hash updates accumulating chunk by chunk are checked too.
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
        "the fetch for editing must not be made read-only"
    );
    let expected: [u8; 32] = Sha256::digest(&content).into();
    assert_eq!(
        digest.get(),
        Some(&expected),
        "the SHA-256 of the contents must be returned"
    );
}

/// The write-back of an edit (#1458) writes the copy's contents to **the very path of the item used
/// for the fetch**. An implementation that rebuilds the destination as "folder + name" (a detour
/// through the transfer) would write to a different entity for same-named files on Google Drive
/// (PR#2568 review P1) — fails if the place written to is not the item's path. It also checks that
/// the listing is reloaded on completion (`Generic`).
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
        "should write exactly once, to the item's path"
    );
    let last = seen.into_inner().unwrap().pop().unwrap();
    assert_eq!(
        (last.processed_items, last.processed_bytes),
        (1, content.len() as u64)
    );
}

/// The fetch for opening (#2880) is made read-only just like the one for diffing, and is notified
/// with a dedicated op kind. Fails on an implementation that does not make it read-only (the same
/// post-processing as Edit) or that mixes up the op kind.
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
        "the fetch for opening must be made read-only"
    );
}

/// The fetch for opening (#2896) marks the copy with the Mark of the Web of the zone the source
/// answers, and only then makes it read-only. Fails if the copy is not marked, or if the mark is
/// written after the copy is read-only (which fails). The source is the local FS, so the zone it
/// answers is the mark of the source file itself.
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

/// When the source answers no zone (`None`), the copy for opening is not marked either (#2896).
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

/// A source that makes the mark unwritable (#2896). When it is asked for the zone (the copy is
/// written, the mark is not yet), it opens the stream of the destination without write sharing
/// and keeps it open. Only delete sharing is allowed, so the job's cleanup (removing the copy)
/// goes through.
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

/// If the mark cannot be written, the fetch for opening fails and leaves no copy (#2896), so an
/// unmarked copy never silently brings back "starts without a warning". Fails if the write
/// failure is swallowed (`let _ =`) or the copy is kept after it.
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
    assert!(
        result.is_err(),
        "the fetch succeeded although the mark could not be written"
    );
    // The deletion takes effect once the held handle is closed.
    drop(fs.holder.lock().unwrap().take());
    assert!(!dest.exists(), "an unmarked copy was left behind");
}

/// The copies for a diff and for editing are not marked even when the source is (#2896): a tool
/// does not run the file, and Office Protected View would stop the edit. Fails if the purpose
/// check is missed.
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
            "the {purpose:?} copy was marked"
        );
    }
}

/// The fetch for opening has a route that carries no listing size and arrives with `size: 0`. The
/// progress total is taken from the origin's `get_item`. Fails if it is not looked up, since the
/// total would stay 0.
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
        "the total is the size from get_item: {:?}",
        seen.iter().map(|p| p.total_bytes).collect::<Vec<_>>()
    );
    assert_eq!(seen.last().unwrap().processed_bytes, content.len() as u64);
}
