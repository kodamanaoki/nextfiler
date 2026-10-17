//! テキスト変換の分析ジョブと変換ジョブ（#1369）。
//!
//! 判定・変換そのものは `text_convert` のユニットテストが押さえている。ここは**ジョブとしての
//! 振る舞い**——`.bak` の確保と後始末、書き換えに失敗したときの元の扱い、部分失敗の集計、
//! キャンセル——を、実ファイル（一時フォルダー）で見る。書き換えの失敗は `FaultyLocalFs` で注入する。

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

/// ローカル FS に、上書き口の失敗を差し込めるようにした FS。削除はごみ箱を通さず直接消す。
struct FaultyLocalFs {
    inner: LocalFileSystem,
    /// `open_overwrite_existing` 自体を失敗させる（元は無傷）。
    fail_overwrite_open: AtomicBool,
    /// `open_overwrite_existing` は開けるが、書き込みで失敗させる（元は空になっている）。
    fail_overwrite_write: AtomicBool,
}

impl FaultyLocalFs {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: LocalFileSystem::new(),
            fail_overwrite_open: AtomicBool::new(false),
            fail_overwrite_write: AtomicBool::new(false),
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
            // 本物を開いて切り詰めたうえで、書き込みだけ失敗させる（元が壊れた状態を再現する）。
            drop(real);
            return Ok(Box::new(FailingWriter));
        }
        Ok(real)
    }
}

/// ジョブを単体で実行する。`on_progress` は進捗のたびに呼ばれる。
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

/// ジョブを実行し、完了通知へ載せた「実変更があったか」（`TransferUndoInfo::changed_any`）も返す。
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

/// 部分失敗で `Err` に終わっても、書き換えた実体があれば完了通知に実変更として載る（PR#2697
/// レビュー P2）。何も書き換えていない失敗は載らない。
///
/// 落ちる条件: `changed_any` を立てない（部分成功が履歴に積まれず、直後の Undo が一つ前の
/// 無関係な操作に届く）／何も書いていない失敗でも立てる。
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
    assert!(changed, "書き換えた good.txt が実変更として載っていない");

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
    assert!(!changed, "何も書き換えていない失敗が実変更になっている");
}

/// 書き込みの途中で失敗した（元を切り詰めた）項目も実変更として載る。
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
        "切り詰めた可能性のある上書きが実変更として載っていない"
    );
}

fn sjis(text: &str) -> Vec<u8> {
    encoding_rs::SHIFT_JIS.encode(text).0.into_owned()
}

/// 一時フォルダーにファイルを書き、`HashTarget` を返す。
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

/// `.bak` は元のバイト列、対象は変換後のバイト列になる。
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

    assert_eq!(read(&dir, "a.txt.bak"), original, ".bak は元のバイト列");
    assert_eq!(read(&dir, "a.txt"), "日本語\r\n".as_bytes());
    let o = outcome.lock().unwrap();
    assert_eq!(o.converted, vec!["a.txt"]);
    assert_eq!(o.backups, vec!["a.txt.bak"]);
    assert!(o.unchanged.is_empty() && o.preserved_backups.is_empty());
}

/// `keep_backup = false` の成功では `.bak` を消す。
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
    assert!(!exists(&dir, "a.txt.bak"), ".bak が残った");
    let o = outcome.lock().unwrap();
    assert_eq!(o.converted, vec!["a.txt"]);
    assert!(o.backups.is_empty());
}

/// 変更なしの項目は書かず、`.bak` も作らない（mtime も動かさない）。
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

    assert!(!exists(&dir, "a.txt.bak"), "変更なしで .bak が作られた");
    assert_eq!(read(&dir, "a.txt"), "日本語\n".as_bytes());
    assert_eq!(
        std::fs::metadata(&a.path).unwrap().modified().unwrap(),
        before,
        "mtime が動いた"
    );
    let o = outcome.lock().unwrap();
    assert_eq!(o.unchanged, vec!["a.txt"]);
    assert!(o.converted.is_empty() && o.backups.is_empty());
}

/// 表せない文字を含む項目だけ飛ばし、ほかは変換する。結果は名前つきの集計になる。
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
    let err = run(&job).expect_err("部分失敗");

    match err {
        AppError::TextNotConverted { names, cause, .. } => {
            assert_eq!(names, "bad.txt", "失敗した 1 件だけが名前に載る");
            assert!(
                matches!(*cause, AppError::TextUnmappable { .. }),
                "{cause:?}"
            );
        }
        other => panic!("TextNotConverted を期待: {other:?}"),
    }
    assert_eq!(read(&dir, "bad.txt"), bad_bytes, "失敗した項目は無傷");
    assert!(
        !exists(&dir, "bad.txt.bak"),
        "失敗した項目に .bak が作られた"
    );
    assert_eq!(read(&dir, "good.txt"), sjis("日本語"));
    assert_eq!(read(&dir, "good.txt.bak"), "日本語".as_bytes());
    assert_eq!(outcome.lock().unwrap().converted, vec!["good.txt"]);
}

/// 対象が 1 件なら包まず、元のエラーをそのまま返す。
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
        other => panic!("TextUnmappable を期待: {other:?}"),
    }
}

/// 既存の `.bak` は上書きせず、空き名（`(2)`）へ進む。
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
        "既存の .bak が書き換わった"
    );
    assert_eq!(read(&dir, "a.txt (2).bak"), original);
    assert_eq!(outcome.lock().unwrap().backups, vec!["a.txt (2).bak"]);
}

/// 上書き口の open が失敗したら、元は無傷なので `.bak` を片付ける。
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

    assert!(!exists(&dir, "a.txt.bak"), ".bak が残った");
    assert_eq!(read(&dir, "a.txt"), original, "元が変わった");
    let o = outcome.lock().unwrap();
    assert!(o.converted.is_empty() && o.backups.is_empty() && o.preserved_backups.is_empty());
}

/// open 後の書き込みが失敗したら、`keep_backup = false` でも `.bak` を残して知らせる。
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

    assert_eq!(read(&dir, "a.txt.bak"), original, ".bak が消えた");
    let o = outcome.lock().unwrap();
    assert_eq!(o.preserved_backups, vec!["a.txt.bak"]);
    assert!(o.backups.is_empty() && o.converted.is_empty());
}

/// キャンセル後の項目には触れない。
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
    // 2 件目（添字 1）の着手の進捗でキャンセルする。1 件目までは済み、3 件目は触れない。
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
        "キャンセル後の項目が変わった"
    );
    assert!(!exists(&dir, "f2.txt.bak"));
    assert_eq!(
        outcome.lock().unwrap().converted,
        vec!["f0.txt", "f1.txt"],
        "着手済みの項目は完了する"
    );
}

/// 分析: 文字コード・改行・sample と、外す理由（バイナリ・上限超え・読めない）。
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
    // 一覧のサイズが上限超え（読まずに外す）。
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
    assert_eq!(r.len(), 6, "入力と同じ件数");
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
        "入力と同じ順"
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
        "sample は先頭 SAMPLE_BYTES まで"
    );

    assert_eq!(r[4].detection.exclusion, Some(Exclusion::TooLarge));
    assert!(r[4].sample.is_empty());

    assert_eq!(r[5].detection.exclusion, Some(Exclusion::Unreadable));
    assert!(r[5].error.is_some(), "読めない理由が載る");
}
