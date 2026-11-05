//! The analysis job and the conversion job for text conversion (#1369).
//!
//! The detection and conversion themselves are covered by the unit tests of `text_convert`. This
//! file looks at **behavior as a job** — securing and cleaning up the `.bak`, how the original is
//! treated when a rewrite fails, the tally of partial failures, and cancellation — with real files
//! (a temporary folder). Rewrite failures are injected with `FaultyLocalFs`.

use super::super::*;
use crate::application::file_hash::HashTarget;
use crate::application::preview::TextEncoding;
use crate::application::text_convert::{
    EolTarget, Exclusion, LineEnding, TEXT_CONVERT_MAX_BYTES, TargetEncoding,
};
use crate::domain::file_system::{
    FileSystem, ListingSink, TransferDest, TrashedItem, WritableFileSystem,
};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// A local FS into which failures of the overwrite opening can be injected. Deletion does not go
/// through the Recycle Bin but removes directly.
struct FaultyLocalFs {
    inner: LocalFileSystem,
    /// Fails `open_overwrite_existing` itself (the original is intact).
    fail_overwrite_open: AtomicBool,
    /// `open_overwrite_existing` can open, but the write fails (the original has become empty).
    fail_overwrite_write: AtomicBool,
    /// `create_file` of this name reports that the server renamed it (a race on Seafile).
    server_renames: Mutex<Option<String>>,
}

impl FaultyLocalFs {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: LocalFileSystem::new(),
            fail_overwrite_open: AtomicBool::new(false),
            fail_overwrite_write: AtomicBool::new(false),
            server_renames: Mutex::new(None),
        })
    }
}

struct FailingWriter;

impl std::io::Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("injected write failure"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl FileSystem for FaultyLocalFs {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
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

    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self)
    }
}

impl WritableFileSystem for FaultyLocalFs {
    fn create_dir_impl(
        &self,
        parent_path: &Path,
        name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        self.inner.create_dir_impl(parent_path, name, owner)
    }

    fn create_file(
        &self,
        parent_path: &Path,
        base_name: &str,
        owner: Option<isize>,
    ) -> Result<PathBuf, AppError> {
        if self.server_renames.lock().unwrap().as_deref() == Some(base_name) {
            return Err(AppError::ServerRenamed {
                requested: base_name.to_string(),
                actual: format!("{base_name} (1)"),
            });
        }
        self.inner.create_file(parent_path, base_name, owner)
    }

    fn rename(&self, target: &Path, new_name: &str, owner: Option<isize>) -> Result<(), AppError> {
        self.inner.rename(target, new_name, owner)
    }

    fn delete_items(
        &self,
        paths: &[PathBuf],
        _names: Option<&[String]>,
        _owner: Option<isize>,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TrashedItem>, AppError> {
        for p in paths {
            std::fs::remove_file(p).map_err(AppError::Io)?;
        }
        Ok(Vec::new())
    }

    fn copy_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn move_items(
        &self,
        _srcs: &[PathBuf],
        _names: Option<&[String]>,
        _dest_names: Option<&[Option<String>]>,
        _dest: &Path,
        _owner: Option<isize>,
        _conflict: &mut crate::domain::job_ui::ConflictResolver,
        _progress_callback: Option<&(dyn Fn(ProgressInfo) + Send + Sync)>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> Result<Vec<TransferDest>, AppError> {
        Err(AppError::Unsupported)
    }

    fn duplicate_item(
        &self,
        _src: &Path,
        _dest_dir: &Path,
        _new_name: &str,
        _owner: Option<isize>,
        _cancellation_token: Option<&AtomicBool>,
    ) -> (Option<PathBuf>, Result<(), AppError>) {
        (None, Err(AppError::Unsupported))
    }

    fn update_timestamps(
        &self,
        _path: &Path,
        _created: Option<std::time::SystemTime>,
        _modified: Option<std::time::SystemTime>,
        _accessed: Option<std::time::SystemTime>,
        _owner: Option<isize>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn set_attributes(&self, _path: &Path, _attributes: u32) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    fn supports_exclusive_create(&self) -> bool {
        self.inner.supports_exclusive_create()
    }

    fn open_write(
        &self,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        self.inner
            .open_write(path, size_hint, progress_callback, cancellation_token)
    }

    fn open_overwrite_existing(
        &self,
        path: &Path,
    ) -> Result<Box<dyn std::io::Write + Send>, AppError> {
        if self.fail_overwrite_open.load(Ordering::Relaxed) {
            return Err(AppError::Io(std::io::Error::other("injected open failure")));
        }
        let real = self.inner.open_overwrite_existing(path)?;
        if self.fail_overwrite_write.load(Ordering::Relaxed) {
            // Open the real one and truncate it, then fail only the write (reproducing a state where
            // the original is corrupted).
            drop(real);
            return Ok(Box::new(FailingWriter));
        }
        Ok(real)
    }
}

/// Runs the job on its own. `on_progress` is called on every progress update.
fn run_with(
    job: &dyn FileJob,
    token: &AtomicBool,
    on_progress: &(dyn Fn(&ProgressInfo) + Send + Sync),
) -> Result<(), AppError> {
    let record = |info: ProgressInfo| on_progress(&info);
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
}

fn run(job: &dyn FileJob) -> Result<(), AppError> {
    run_with(job, &AtomicBool::new(false), &|_| {})
}

/// Runs the job and also returns "whether there was a real change" (`TransferUndoInfo::changed_any`)
/// carried in the completion notification.
fn run_reporting_change(job: &dyn FileJob) -> (Result<(), AppError>, bool) {
    let progress: &(dyn Fn(ProgressInfo) + Send + Sync) = &|_| {};
    let token = AtomicBool::new(false);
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
    let result = job.execute(&ctx);
    let changed = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .is_some_and(|i| i.changed_any);
    (result, changed)
}

/// Even if a partial failure ends in `Err`, if any entity was rewritten it is carried in the
/// completion notification as a real change (PR#2697 review P2). A failure that rewrote nothing is
/// not carried.
///
/// Fails when: `changed_any` is not set (a partial success is not pushed onto the history, and the
/// Undo right afterwards reaches the previous unrelated operation) / it is set even for a failure
/// that wrote nothing.
#[test]
fn partial_failure_reports_the_change_to_history() {
    let dir = TempDir::new().unwrap();
    let bad = put(&dir, "bad.txt", "😀".as_bytes());
    let good = put(&dir, "good.txt", "日本語".as_bytes());
    let (job, _) = convert_job(
        FaultyLocalFs::new(),
        vec![
            item(&bad, TextEncoding::Utf8),
            item(&good, TextEncoding::Utf8),
        ],
        TargetEncoding::ShiftJis,
        true,
    );
    let (result, changed) = run_reporting_change(&job);
    assert!(result.is_err());
    assert!(
        changed,
        "the rewritten good.txt is not carried as a real change"
    );

    let dir = TempDir::new().unwrap();
    let bad = put(&dir, "bad.txt", "😀".as_bytes());
    let (job, _) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&bad, TextEncoding::Utf8)],
        TargetEncoding::ShiftJis,
        true,
    );
    let (result, changed) = run_reporting_change(&job);
    assert!(result.is_err());
    assert!(
        !changed,
        "a failure that rewrote nothing has become a real change"
    );
}

/// An item that failed midway through writing (the original was truncated) is also carried as a real
/// change.
#[test]
fn write_failure_reports_the_change_to_history() {
    let dir = TempDir::new().unwrap();
    let a = put(&dir, "a.txt", &sjis("日本語"));
    let fs = FaultyLocalFs::new();
    fs.fail_overwrite_write.store(true, Ordering::Relaxed);
    let (job, _) = convert_job(
        fs,
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        false,
    );
    let (result, changed) = run_reporting_change(&job);
    assert!(result.is_err());
    assert!(
        changed,
        "an overwrite that may have truncated the file is not carried as a real change"
    );
}

fn sjis(text: &str) -> Vec<u8> {
    encoding_rs::SHIFT_JIS.encode(text).0.into_owned()
}

/// Writes a file into the temporary folder and returns a `HashTarget`.
fn put(dir: &TempDir, name: &str, bytes: &[u8]) -> HashTarget {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write");
    HashTarget {
        path,
        name: name.to_string(),
        size: bytes.len() as u64,
    }
}

fn item(target: &HashTarget, source: TextEncoding) -> ConvertItem {
    ConvertItem {
        target: target.clone(),
        source,
    }
}

fn convert_job(
    fs: Arc<FaultyLocalFs>,
    items: Vec<ConvertItem>,
    target: TargetEncoding,
    keep_backup: bool,
) -> (ConvertTextJob, Arc<Mutex<ConvertTextOutcome>>) {
    let outcome = Arc::new(Mutex::new(ConvertTextOutcome::default()));
    let job = ConvertTextJob {
        items,
        fs,
        target,
        eol: EolTarget::Keep,
        keep_backup,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn read(dir: &TempDir, name: &str) -> Vec<u8> {
    std::fs::read(dir.path().join(name)).expect("read")
}

fn exists(dir: &TempDir, name: &str) -> bool {
    dir.path().join(name).exists()
}

/// The `.bak` holds the original bytes, and the target holds the converted bytes.
#[test]
fn convert_writes_bak_with_original_then_target() {
    let dir = TempDir::new().unwrap();
    let original = sjis("日本語\r\n");
    let a = put(&dir, "a.txt", &original);
    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        true,
    );
    run(&job).expect("convert");

    assert_eq!(
        read(&dir, "a.txt.bak"),
        original,
        "the .bak holds the original bytes"
    );
    assert_eq!(read(&dir, "a.txt"), "日本語\r\n".as_bytes());
    let o = outcome.lock().unwrap();
    assert_eq!(o.converted, vec!["a.txt"]);
    assert_eq!(o.backups, vec!["a.txt.bak"]);
    assert!(o.unchanged.is_empty() && o.preserved_backups.is_empty());
}

/// On success with `keep_backup = false`, the `.bak` is deleted.
#[test]
fn no_keep_removes_bak_after_success() {
    let dir = TempDir::new().unwrap();
    let a = put(&dir, "a.txt", &sjis("日本語"));
    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        false,
    );
    run(&job).expect("convert");

    assert_eq!(read(&dir, "a.txt"), "日本語".as_bytes());
    assert!(!exists(&dir, "a.txt.bak"), "the .bak remained");
    let o = outcome.lock().unwrap();
    assert_eq!(o.converted, vec!["a.txt"]);
    assert!(o.backups.is_empty());
}

/// An unchanged item is not written, and no `.bak` is created (the mtime is not moved either).
#[test]
fn unchanged_file_is_untouched_and_gets_no_bak() {
    let dir = TempDir::new().unwrap();
    let a = put(&dir, "a.txt", "日本語\n".as_bytes());
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
    std::fs::File::options()
        .write(true)
        .open(&a.path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let before = std::fs::metadata(&a.path).unwrap().modified().unwrap();

    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&a, TextEncoding::Utf8)],
        TargetEncoding::Utf8,
        true,
    );
    run(&job).expect("convert");

    assert!(
        !exists(&dir, "a.txt.bak"),
        "a .bak was created for an unchanged item"
    );
    assert_eq!(read(&dir, "a.txt"), "日本語\n".as_bytes());
    assert_eq!(
        std::fs::metadata(&a.path).unwrap().modified().unwrap(),
        before,
        "the mtime moved"
    );
    let o = outcome.lock().unwrap();
    assert_eq!(o.unchanged, vec!["a.txt"]);
    assert!(o.converted.is_empty() && o.backups.is_empty());
}

/// Only items containing unrepresentable characters are skipped; the others are converted. The
/// result becomes a tally with names.
#[test]
fn unmappable_item_skipped_others_converted() {
    let dir = TempDir::new().unwrap();
    let bad_bytes = "絵文字😀".as_bytes().to_vec();
    let bad = put(&dir, "bad.txt", &bad_bytes);
    let good = put(&dir, "good.txt", "日本語".as_bytes());
    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        vec![
            item(&bad, TextEncoding::Utf8),
            item(&good, TextEncoding::Utf8),
        ],
        TargetEncoding::ShiftJis,
        true,
    );
    let err = run(&job).expect_err("partial failure");

    match err {
        AppError::TextNotConverted { names, cause, .. } => {
            assert_eq!(
                names, "bad.txt",
                "only the 1 failed item appears in the names"
            );
            assert!(
                matches!(*cause, AppError::TextUnmappable { .. }),
                "{cause:?}"
            );
        }
        other => panic!("expected TextNotConverted: {other:?}"),
    }
    assert_eq!(
        read(&dir, "bad.txt"),
        bad_bytes,
        "the failed item is intact"
    );
    assert!(
        !exists(&dir, "bad.txt.bak"),
        "a .bak was created for the failed item"
    );
    assert_eq!(read(&dir, "good.txt"), sjis("日本語"));
    assert_eq!(read(&dir, "good.txt.bak"), "日本語".as_bytes());
    assert_eq!(outcome.lock().unwrap().converted, vec!["good.txt"]);
}

/// If there is only 1 target, it is not wrapped and the original error is returned as is.
#[test]
fn single_item_failure_is_not_wrapped() {
    let dir = TempDir::new().unwrap();
    let bad = put(&dir, "bad.txt", "😀".as_bytes());
    let (job, _) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&bad, TextEncoding::Utf8)],
        TargetEncoding::ShiftJis,
        true,
    );
    match run(&job) {
        Err(AppError::TextUnmappable { ch, target }) => {
            assert_eq!(ch, "😀");
            assert_eq!(target, "Shift_JIS");
        }
        other => panic!("expected TextUnmappable: {other:?}"),
    }
}

/// An existing `.bak` is not overwritten; it proceeds to a free name (`(2)`).
#[test]
fn existing_bak_is_not_overwritten() {
    let dir = TempDir::new().unwrap();
    let original = sjis("日本語");
    let a = put(&dir, "a.txt", &original);
    std::fs::write(dir.path().join("a.txt.bak"), b"KEEP ME").unwrap();
    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        true,
    );
    run(&job).expect("convert");

    assert_eq!(
        read(&dir, "a.txt.bak"),
        b"KEEP ME",
        "the existing .bak was rewritten"
    );
    assert_eq!(read(&dir, "a.txt (2).bak"), original);
    assert_eq!(outcome.lock().unwrap().backups, vec!["a.txt (2).bak"]);
}

/// A candidate the server renamed was taken, so it proceeds to the next one as for an existing
/// `.bak` (#2975).
///
/// Fails when: `ServerRenamed` is not treated as a taken name, and the conversion stops.
#[test]
fn reserve_backup_advances_when_the_server_renamed_the_candidate() {
    let dir = TempDir::new().unwrap();
    let original = sjis("日本語");
    let a = put(&dir, "a.txt", &original);
    let fs = FaultyLocalFs::new();
    *fs.server_renames.lock().unwrap() = Some("a.txt.bak".to_string());
    let (job, outcome) = convert_job(
        fs,
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        true,
    );
    run(&job).expect("convert");

    assert_eq!(read(&dir, "a.txt (2).bak"), original);
    assert_eq!(outcome.lock().unwrap().backups, vec!["a.txt (2).bak"]);
}

/// If the open of the overwrite opening fails, the original is intact, so the `.bak` is cleaned up.
#[test]
fn overwrite_open_failure_removes_bak_and_keeps_original() {
    let dir = TempDir::new().unwrap();
    let original = sjis("日本語");
    let a = put(&dir, "a.txt", &original);
    let fs = FaultyLocalFs::new();
    fs.fail_overwrite_open.store(true, Ordering::Relaxed);
    let (job, outcome) = convert_job(
        fs,
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        true,
    );
    assert!(run(&job).is_err());

    assert!(!exists(&dir, "a.txt.bak"), "the .bak remained");
    assert_eq!(read(&dir, "a.txt"), original, "the original changed");
    let o = outcome.lock().unwrap();
    assert!(o.converted.is_empty() && o.backups.is_empty() && o.preserved_backups.is_empty());
}

/// If the write after open fails, the `.bak` is kept and reported even with `keep_backup = false`.
#[test]
fn write_failure_keeps_bak_even_without_keep() {
    let dir = TempDir::new().unwrap();
    let original = sjis("日本語");
    let a = put(&dir, "a.txt", &original);
    let fs = FaultyLocalFs::new();
    fs.fail_overwrite_write.store(true, Ordering::Relaxed);
    let (job, outcome) = convert_job(
        fs,
        vec![item(&a, TextEncoding::ShiftJis)],
        TargetEncoding::Utf8,
        false,
    );
    assert!(run(&job).is_err());

    assert_eq!(read(&dir, "a.txt.bak"), original, "the .bak disappeared");
    let o = outcome.lock().unwrap();
    assert_eq!(o.preserved_backups, vec!["a.txt.bak"]);
    assert!(o.backups.is_empty() && o.converted.is_empty());
}

/// Items after cancellation are not touched.
#[test]
fn cancel_between_items() {
    let dir = TempDir::new().unwrap();
    let originals: Vec<Vec<u8>> = (0..3).map(|i| sjis(&format!("日本語{i}"))).collect();
    let targets: Vec<HashTarget> = originals
        .iter()
        .enumerate()
        .map(|(i, b)| put(&dir, &format!("f{i}.txt"), b))
        .collect();
    let (job, outcome) = convert_job(
        FaultyLocalFs::new(),
        targets
            .iter()
            .map(|t| item(t, TextEncoding::ShiftJis))
            .collect(),
        TargetEncoding::Utf8,
        true,
    );
    let token = AtomicBool::new(false);
    // Cancel on the progress of starting the 2nd item (index 1). Up to the 1st is done, and the 3rd is
    // not touched.
    let result = run_with(&job, &token, &|info| {
        if info.processed_items == 1 {
            token.store(true, Ordering::Relaxed);
        }
    });

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "{result:?}"
    );
    assert_eq!(
        read(&dir, "f2.txt"),
        originals[2],
        "an item after cancellation changed"
    );
    assert!(!exists(&dir, "f2.txt.bak"));
    assert_eq!(
        outcome.lock().unwrap().converted,
        vec!["f0.txt", "f1.txt"],
        "an item already started completes"
    );
}

/// Analysis: character encoding, line endings, sample, and the reasons for exclusion (binary, over
/// the limit, unreadable).
#[test]
fn analyze_reports_detection_sample_and_exclusions() {
    let dir = TempDir::new().unwrap();
    let sj = put(&dir, "sjis.txt", &sjis("日本語のテキスト\r\n"));
    let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
    bom_bytes.extend_from_slice("日本語\n".as_bytes());
    let bom = put(&dir, "bom.txt", &bom_bytes);
    let bin = put(&dir, "bin.dat", b"abc\0def");
    let mut big_ascii = vec![b'a'; 10_000];
    big_ascii.push(b'\n');
    let long = put(&dir, "long.txt", &big_ascii);
    // The listing size is over the limit (excluded without reading).
    let mut huge = put(&dir, "huge.txt", b"small");
    huge.size = TEXT_CONVERT_MAX_BYTES + 1;
    let missing = HashTarget {
        path: dir.path().join("missing.txt"),
        name: "missing.txt".to_string(),
        size: 3,
    };

    let outcome = Arc::new(Mutex::new(Vec::new()));
    let job = AnalyzeTextJob {
        items: vec![sj.clone(), bom.clone(), bin, long, huge, missing],
        fs: Arc::new(LocalFileSystem::new()),
        ansi: TextEncoding::ShiftJis,
        outcome: outcome.clone(),
    };
    run(&job).expect("analyze");

    let r = outcome.lock().unwrap();
    assert_eq!(r.len(), 6, "the same count as the input");
    let names: Vec<&str> = r.iter().map(|a| a.target.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "sjis.txt",
            "bom.txt",
            "bin.dat",
            "long.txt",
            "huge.txt",
            "missing.txt"
        ],
        "the same order as the input"
    );

    assert_eq!(r[0].detection.encoding, Some(TextEncoding::ShiftJis));
    assert_eq!(r[0].detection.line_ending, LineEnding::Crlf);
    assert_eq!(r[0].sample, sjis("日本語のテキスト\r\n"));
    assert!(r[0].error.is_none());

    assert_eq!(r[1].detection.encoding, Some(TextEncoding::Utf8));
    assert!(r[1].detection.bom);
    assert_eq!(r[1].detection.line_ending, LineEnding::Lf);

    assert_eq!(r[2].detection.exclusion, Some(Exclusion::Binary));
    assert_eq!(r[2].detection.encoding, None);

    assert_eq!(r[3].detection.exclusion, None);
    assert_eq!(
        r[3].sample.len(),
        crate::application::text_convert::SAMPLE_BYTES,
        "the sample is up to the leading SAMPLE_BYTES"
    );

    assert_eq!(r[4].detection.exclusion, Some(Exclusion::TooLarge));
    assert!(r[4].sample.is_empty());

    assert_eq!(r[5].detection.exclusion, Some(Exclusion::Unreadable));
    assert!(
        r[5].error.is_some(),
        "the reason it is unreadable is carried"
    );
}
