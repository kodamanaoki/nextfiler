//! Tests for reading the source in full first in a same-instance transfer (#2796).
//!
//! WPD refuses `begin_upload` and the overwrite's set-aside rename with `ERROR_BUSY` while a download
//! stream is open on the same device. `BusyDeviceFs` (`crate::tests::mocks`) reproduces that device
//! on top of `MockFileSystem`.

use super::super::{CopyJob, FileJob, JobContext, MoveJob, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ProgressInfo, TransferSource};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{BusyDeviceFs, CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const SRC: &str = "C:\\src\\hello.txt";
const SRC_DIR: &str = "C:\\src";
const DEST_DIR: &str = "C:\\dest";
const DEST_FILE: &str = "C:\\dest\\hello.txt";

fn payload() -> Vec<u8> {
    (0..20_000u32).map(|i| (i % 251) as u8).collect()
}

/// The inner mock holding `payload()` as the source (`dest_exists` if a same-named item is placed
/// at the destination).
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
        probe_sources: Vec::new(),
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
        probe_sources: Vec::new(),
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

/// Runs a job that copies `SRC` to `dest` within the same FS (a move if `is_move`).
fn run_job_into(fs: Arc<dyn FileSystem>, dest: &str, is_move: bool) -> Result<(), AppError> {
    run_job_from(fs, SRC, dest, is_move)
}

/// Runs a job that copies `src` to `dest` within the same FS (a move if `is_move`). Conflicts are
/// always answered with [Overwrite].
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
            probe_sources: Vec::new(),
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
            probe_sources: Vec::new(),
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

/// Calls `cross_fs_copy_items` directly (for tests that want to observe progress and cancellation).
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

/// With the same instance and the flag true, both copy and move have the source closed before
/// writing. Fails when: the source is streamed without being read in full (the reader is still alive
/// at the time of `open_write` and it gets BUSY).
#[test]
fn same_instance_closes_source_before_write() {
    for is_move in [false, true] {
        let inner = inner_with_source(false);
        let written = inner.write_data.clone();
        let alive = Arc::new(AtomicUsize::new(0));
        let fs = Arc::new(BusyDeviceFs::new(inner, true, alive.clone()));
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
            "the destination's contents match the source (is_move={is_move})"
        );
        assert_eq!(alive.load(Ordering::SeqCst), 0);
    }
}

/// An overwrite where a same-named item exists at the destination also succeeds.
/// Fails when: the `open_write` after passing the overwrite's conflict resolution runs while the
/// reader is alive (WPD's set-aside rename is inside `open_write`, so keeping the order here puts it
/// after the full read).
#[test]
fn same_instance_overwrite_closes_source_first() {
    let inner = inner_with_source(true);
    let written = inner.write_data.clone();
    let calls = inner.calls.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let fs: Arc<dyn FileSystem> = Arc::new(BusyDeviceFs::new(inner, true, alive));

    let res = run_copy_job(fs.clone(), fs.clone());
    assert!(res.is_ok(), "{res:?}");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..))),
        "an overwrite also proceeds as far as open_write"
    );
    assert!(written_values(&written).contains(&payload()));
}

/// Even with the flag true, if the source and destination are separate instances it is not read in
/// full (it stays streaming). Fails when: it reads in full on the flag alone without looking at
/// `is_same_filesystem` (the alive count at the time of `open_write` becomes 0).
#[test]
fn different_instances_keep_streaming() {
    let alive = Arc::new(AtomicUsize::new(0));
    let src = BusyDeviceFs::new(inner_with_source(false), true, alive.clone());
    let mut dest = BusyDeviceFs::new(MockFileSystem::new(vec![]), true, alive.clone());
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

/// Even for the same instance, with the flag false it is streaming as before.
/// Fails when: it always reads in full for the same instance without looking at the flag.
#[test]
fn flag_off_keeps_streaming() {
    let inner = inner_with_source(false);
    let written = inner.write_data.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = BusyDeviceFs::new(inner, false, alive);
    fs.busy_while_reading = false;
    let at_open = fs.alive_at_open_write.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    let res = run_copy_job(dyn_fs.clone(), dyn_fs.clone());
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(*at_open.lock().unwrap(), vec![1]);
    assert!(written_values(&written).contains(&payload()));
}

/// If cancellation is raised midway through the full read, nothing is opened at the destination.
/// Fails when: cancellation is not checked during the full read / it proceeds to `open_write` /
/// `create_file` after cancellation.
#[test]
fn cancel_while_spooling_writes_nothing() {
    let cancel = Arc::new(AtomicBool::new(false));
    let inner = inner_with_source(false);
    let calls = inner.calls.clone();
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = BusyDeviceFs::new(inner, true, alive.clone());
    fs.cancel_on_read = Some(cancel.clone());
    let at_open = fs.alive_at_open_write.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    // Cancellation is raised on the first `read`. The full read notices before the next chunk and
    // stops.
    let res = run_cross(dyn_fs.clone(), dyn_fs, &|_| {}, Some(&*cancel));
    assert!(matches!(res, Err(AppError::OperationCancelled)), "{res:?}");
    assert!(
        at_open.lock().unwrap().is_empty(),
        "open_write is not called"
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
    assert_eq!(alive.load(Ordering::SeqCst), 0, "the reader is closed");
}

/// When read in full, progress advances monotonically on a single bar and fills to 2×size at the
/// end. Fails when: the write progress carries no offset and goes back to 0 / the denominator does
/// not become twice the actual length.
#[test]
fn spool_progress_is_monotonic() {
    let inner = inner_with_source(false);
    let alive = Arc::new(AtomicUsize::new(0));
    let fs: Arc<dyn FileSystem> = Arc::new(BusyDeviceFs::new(inner, true, alive));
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
        "processed_bytes never decreases: {:?}",
        log.iter().map(|i| i.processed_bytes).collect::<Vec<_>>()
    );
    let last = log.last().expect("progress is reported");
    assert_eq!(last.total_bytes, 2 * size);
    assert_eq!(last.processed_bytes, last.total_bytes);
    assert!(
        log.iter().any(|i| i.processed_bytes == size),
        "passes through the boundary of the full read's completion (len)"
    );
}

/// For an item read in full, the actual length read is declared as the size hint, not the size from
/// the listing. Fails when: the hint is reverted to `item.size` (0 here) or to the progress
/// denominator (twice the actual length) — WPD does not commit a write that disagrees with the
/// declared length.
#[test]
fn spooled_write_declares_the_read_length() {
    let alive = Arc::new(AtomicUsize::new(0));
    let mut fs = BusyDeviceFs::new(inner_with_source(false), true, alive);
    fs.lists_zero_size = true;
    let hints = fs.size_hints.clone();
    let dyn_fs: Arc<dyn FileSystem> = Arc::new(fs);

    let res = run_copy_job(dyn_fs.clone(), dyn_fs);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(*hints.lock().unwrap(), vec![Some(payload().len() as u64)]);
}

/// Whether there was a delete call.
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

/// An FS that writes while reading in the same instance (the shape of SFTP / FTP; #2801). It does
/// not refuse writes during a read.
fn streaming_fs(inner: MockFileSystem) -> BusyDeviceFs {
    let mut fs = BusyDeviceFs::new(inner, false, Arc::new(AtomicUsize::new(0)));
    fs.busy_while_reading = false;
    fs
}

/// If the existing item is the source itself (putting it back into the same folder), nothing is
/// written even if overwrite was chosen, and a move does not delete the source either. This holds
/// not only for an FS that reads in full (WPD; #2796) but also for an FS that writes while reading
/// (SFTP / FTP; #2801). Fails when: it overwrites itself (`open_write` is called; on SFTP the source
/// gets truncated here) / a move then deletes the source and loses the only entity.
#[test]
fn same_instance_skips_overwriting_the_source_itself() {
    for needs_closed in [true, false] {
        for is_move in [false, true] {
            let inner = MockFileSystem::new(vec![SRC]);
            inner.set_read_data(PathBuf::from(SRC), payload());
            let calls = inner.calls.clone();
            let fs = if needs_closed {
                Arc::new(BusyDeviceFs::new(
                    inner,
                    true,
                    Arc::new(AtomicUsize::new(0)),
                ))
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
                "does not write to itself ({case})"
            );
            assert!(dyn_fs.exists(Path::new(SRC)), "the source remains ({case})");
            assert!(
                !deleted_anything(&calls),
                "does not delete the source ({case})"
            );
        }
    }
}

/// Even for a pair that opened the same physical archive in **separate instances** (the shape of the
/// same archive opened in two panes), it does not overwrite if the conflicting counterpart is the
/// source itself. The instances differ, so it does not take native transfer and comes to streaming.
/// Fails when: the decision of being the source itself looks only at instance identity
/// (`is_same_filesystem`) and not at the same storage (`is_same_store`) (the destination's
/// `open_write` is called).
#[test]
fn same_backing_store_in_another_instance_skips_the_source_itself() {
    use crate::tests::mocks::MockBackedFs;
    const ARCHIVE: &str = "C:\\work\\a.zip";
    let src_base = MockFileSystem::new(vec![SRC]);
    src_base.set_read_data(PathBuf::from(SRC), payload());
    // The same entry is visible from the destination's instance too.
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
        "does not write to the very entry of the same archive"
    );
}

/// Even for an FS that writes while reading, if the conflicting counterpart is an **entity separate
/// from** the source, it overwrites as before and a move deletes the source. Fails when: the
/// decision of being the source itself is too broad (merely being the same instance) and skips
/// even overwrites of a separate entity.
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
            "overwrites the destination's existing item with the source's contents (is_move={is_move})"
        );
        assert_eq!(
            deleted_anything(&calls),
            is_move,
            "only a move deletes the source (is_move={is_move})"
        );
    }
}

/// When a folder is carried to its own parent (the same-named folder at the destination is itself;
/// within the merge, a child conflicts with itself), the child is not overwritten onto itself and a
/// move does not delete the folder either. Fails when: a child within the merge is overwritten onto
/// itself (on SFTP the contents become empty) / the folder is treated as fully carried although the
/// child was skipped, and a move deletes the whole source folder.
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
            "does not write the child onto itself (is_move={is_move})"
        );
        assert!(
            dyn_fs.exists(Path::new(SRC)),
            "the child remains (is_move={is_move})"
        );
        assert!(
            !deleted_anything(&calls),
            "does not delete the source folder (is_move={is_move})"
        );
    }
}

/// A conflict where the raw paths match is skipped as the source itself, even if `canonicalize_path`
/// resolves only one side to a different value (the shape where, due to a communication failure,
/// only one side was folded back to the input as is).
/// Fails when: there is no short-circuit on the raw path, and a resolution on only one side leads
/// to a mismatch and proceeds to overwrite (`open_write` is called).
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
    assert!(
        at_open.lock().unwrap().is_empty(),
        "does not write to itself"
    );
    assert!(dyn_fs.exists(Path::new(SRC)), "the source remains");
    assert!(!deleted_anything(&calls), "does not delete the source");
}
