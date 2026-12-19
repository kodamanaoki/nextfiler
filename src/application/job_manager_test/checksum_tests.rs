//! The checksum-file creation job and the bulk verification job (#1391).
//!
//! Formatting, parsing and the digests themselves are covered by the unit tests of
//! `checksum_file` / `file_hash`. What is checked here is the **behavior as a job** — the
//! conflict check before writing, writing nothing if even one item cannot be read, the cleanup
//! on cancellation, resolving names by matching against the listing, and reading the same file
//! only once.

use super::super::*;
use crate::application::checksum_file::{
    ChecksumCreateMode, ChecksumCreateOutcome, ChecksumFormat, ChecksumSourceProblem,
    ChecksumVerdict, ChecksumVerifyOutcome, MAX_CHECKSUM_FILE_BYTES, format_document,
};
use crate::application::file_hash::{HashAlgorithm, HashTarget, hash_stream};
use crate::domain::file_system::{FileItem, FileType, ProgressInfo};
use crate::tests::mocks::{CallLog, MockFileSystem, MockReadOnlyFs};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const DIR: &str = "C:/work";

fn path(name: &str) -> PathBuf {
    PathBuf::from(format!("{DIR}/{name}"))
}

fn target(name: &str, size: u64) -> HashTarget {
    HashTarget {
        path: path(name),
        name: name.to_string(),
        size,
    }
}

fn file_item(dir: &str, name: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{dir}/{name}")),
        FileType::File,
        size,
        None,
        0,
    )
}

fn dir_item(dir: &str, name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{dir}/{name}")),
        FileType::Directory,
        0,
        None,
        0,
    )
}

/// A mock FS with files laid out directly under `DIR` (with contents).
fn mock_with_files(files: &[(&str, &[u8])]) -> Arc<MockFileSystem> {
    let fs = MockFileSystem::new(vec![DIR]);
    let mut items = Vec::new();
    for (name, data) in files {
        fs.set_read_data(path(name), data.to_vec());
        items.push(file_item(DIR, name, data.len() as u64));
    }
    fs.set_directory_listing(PathBuf::from(DIR), items);
    Arc::new(fs)
}

fn hex(algorithm: HashAlgorithm, data: &[u8]) -> String {
    let mut reader = std::io::Cursor::new(data.to_vec());
    hash_stream(&mut reader, &[algorithm], None, None, &|_| {})
        .unwrap()
        .get(algorithm)
        .unwrap()
        .to_string()
}

/// Runs a job on its own. `on_progress` is called on every progress notification.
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

fn create_job(
    fs: Arc<dyn FileSystem>,
    items: Vec<HashTarget>,
    format: ChecksumFormat,
    mode: ChecksumCreateMode,
) -> (CreateChecksumJob, Arc<Mutex<Option<ChecksumCreateOutcome>>>) {
    let outcome = Arc::new(Mutex::new(None));
    let job = CreateChecksumJob {
        items,
        fs,
        dest_dir: PathBuf::from(DIR),
        format,
        mode,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn verify_job(
    fs: Arc<dyn FileSystem>,
    sources: Vec<HashTarget>,
) -> (VerifyChecksumJob, Arc<Mutex<ChecksumVerifyOutcome>>) {
    let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
    let job = VerifyChecksumJob {
        sources,
        fs,
        base_dir: PathBuf::from(DIR),
        // The tests read with a fixed value that does not depend on the OS language edition.
        ansi: crate::application::preview::TextEncoding::Windows1252,
        outcome: outcome.clone(),
    };
    (job, outcome)
}

fn verdicts(outcome: &Arc<Mutex<ChecksumVerifyOutcome>>) -> Vec<ChecksumVerdict> {
    outcome
        .lock()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.verdict.clone())
        .collect()
}

fn open_reads(fs: &MockFileSystem, p: &PathBuf) -> usize {
    fs.get_calls()
        .iter()
        .filter(|c| matches!(c, CallLog::OpenRead(x) if x == p))
        .count()
}

/// Several files into one. The contents match the expected value of `format_document` exactly
/// (in selection order). Fails when: any of the line order, the format, the output destination
/// or the output name changes.
#[test]
fn create_combined_writes_all_lines() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("b.bin", 5), target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: "out.sha256".to_string(),
        },
    );
    run(&job).expect("succeeds");

    let expected = format_document(
        ChecksumFormat::Sha256,
        &[
            ("b.bin".to_string(), hex(HashAlgorithm::Sha256, b"hello")),
            ("a.txt".to_string(), hex(HashAlgorithm::Sha256, b"abc")),
        ],
    );
    let body = fs
        .get_write_data(&path("out.sha256"))
        .expect("it is written");
    assert_eq!(String::from_utf8(body).unwrap(), expected);
    assert!(
        expected
            .contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *a.txt\n")
    );
    assert_eq!(
        outcome.lock().unwrap().as_ref().unwrap().written,
        vec![path("out.sha256")]
    );
}

/// One `<name>.<ext>` per file. Fails when: the output naming rule or the one-line-each
/// separation breaks.
#[test]
fn create_per_file_writes_one_file_each() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    run(&job).expect("succeeds");

    let a = String::from_utf8(fs.get_write_data(&path("a.txt.md5")).unwrap()).unwrap();
    let b = String::from_utf8(fs.get_write_data(&path("b.bin.md5")).unwrap()).unwrap();
    assert_eq!(a, "900150983cd24fb0d6963f7d28e17f72 *a.txt\n");
    assert_eq!(b, format!("{} *b.bin\n", hex(HashAlgorithm::Md5, b"hello")));
    assert_eq!(
        outcome.lock().unwrap().as_ref().unwrap().written,
        vec![path("a.txt.md5"), path("b.bin.md5")]
    );
}

/// If the output name already exists, not a single byte is written and no hash is computed (the
/// input is not opened). Fails when: the conflict check moves after the computation or the
/// writing.
#[test]
fn create_refuses_when_name_taken_without_writing() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("out.sha256", b"old")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: "out.sha256".to_string(),
        },
    );
    let err = run(&job).expect_err("it conflicts");
    assert!(matches!(err, AppError::AlreadyExists(ref n) if n == "out.sha256"));

    assert!(
        fs.get_write_data(&path("out.sha256")).is_none(),
        "the existing one is not rewritten"
    );
    assert_eq!(
        open_reads(&fs, &path("a.txt")),
        0,
        "it stops before hashing"
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..) | CallLog::CreateFile(..))),
        "nothing is created"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// Output-name conflicts are checked with case folded (in PerFile, `a.txt` and `A.TXT` get the
/// same output name).
#[test]
fn create_refuses_output_names_that_collide_with_each_other() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("A.TXT", b"abd")]);
    // The mock reads two spellings in one listing as evidence of a case-sensitive folder; this
    // test is about an ordinary one.
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::IgnoreCase);
    let (job, _) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("A.TXT", 3)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::AlreadyExists(_))));
    assert_eq!(open_reads(&fs, &path("a.txt")), 0);
}

/// If the 2nd item cannot be read, nothing is written (no partial checksum file is created).
#[test]
fn create_writes_nothing_when_a_source_is_unreadable() {
    // b.bin is in the listing but has no contents = open_read fails.
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Sha1,
        ChecksumCreateMode::Combined {
            name: "out.sha1".to_string(),
        },
    );
    let err = run(&job).expect_err("it cannot be read");
    assert!(matches!(err, AppError::Io(_)));
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(..) | CallLog::CreateFile(..))),
        "nothing is written"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// If canceled after writing one in PerFile, what was created is cleaned up by permanent
/// deletion.
#[test]
fn create_cancel_removes_partial_outputs() {
    let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    let cancel = AtomicBool::new(false);
    // Cancel on the report that the 1st (a.txt.md5) has been written.
    let on_progress = |info: &ProgressInfo| {
        if info.current_item_name == "a.txt.md5" {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let err = run_with(&job, &cancel, &on_progress).expect_err("it is canceled");
    assert!(matches!(err, AppError::OperationCancelled));

    let deleted: Vec<Vec<PathBuf>> = fs
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(paths) => Some(paths),
            _ => None,
        })
        .collect();
    assert_eq!(
        deleted,
        vec![vec![path("a.txt.md5")]],
        "only the one that was created is cleaned up"
    );
    assert!(
        !fs.get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if *p == path("b.bin.md5"))),
        "the 2nd is not created after cancellation"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// Even if a same-named file appears after the free-name check (during hash computation), that
/// file is neither truncated nor deleted. The output is written after securing the entity with
/// `create_file`, so it stops at the point where securing fails.
#[test]
fn create_does_not_touch_an_output_that_appeared_after_the_check() {
    // The 1st can be created, but the 2nd was created by someone after the check (the listing).
    // It is not in the listing and only the entity exists — the mock's `create_file` returns
    // `AlreadyExists`, as declared for exclusive creation.
    let mut inner = MockFileSystem::new(vec![DIR]);
    inner.existing_paths.push(path("b.bin.md5"));
    let mut items = Vec::new();
    for (name, data) in [("a.txt", &b"abc"[..]), ("b.bin", &b"hello"[..])] {
        inner.set_read_data(path(name), data.to_vec());
        items.push(file_item(DIR, name, data.len() as u64));
    }
    inner.set_directory_listing(PathBuf::from(DIR), items);
    let fs = Arc::new(inner);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3), target("b.bin", 5)],
        ChecksumFormat::Md5,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("it fails because the 2nd cannot be secured");
    assert!(
        matches!(err, AppError::AlreadyExists(ref n) if n == "b.bin.md5"),
        "{err:?}"
    );
    let calls = fs.get_calls();
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if *p == path("b.bin.md5"))),
        "must not write to an output that could not be secured: {calls:?}"
    );
    let deleted: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::DeleteItemsPermanently(paths) => Some(paths.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        deleted,
        vec![path("a.txt.md5")],
        "cleanup covers only the 1st that it created (the 2nd that appeared is not deleted)"
    );
    assert!(outcome.lock().unwrap().is_none());
}

#[test]
fn create_requires_writable_fs() {
    let inner = MockFileSystem::new(vec![DIR]);
    inner.set_read_data(path("a.txt"), b"abc".to_vec());
    let fs: Arc<dyn FileSystem> = Arc::new(MockReadOnlyFs(inner));
    let (job, _) = create_job(
        fs,
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::Unsupported)));
}

/// In SFV, a name starting with `;` would be skipped as a comment during verification and
/// silently drop out, so it is refused before writing (neither read nor written). The same name
/// can be written in the GNU format.
#[test]
fn create_refuses_sfv_names_that_would_read_as_comments() {
    let fs = mock_with_files(&[(";readme.txt", b"abc")]);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target(";readme.txt", 3)],
        ChecksumFormat::Sfv,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("it cannot be written in SFV");
    assert!(
        matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == ";readme.txt"),
        "{err:?}"
    );
    assert!(
        !fs.get_calls().iter().any(|c| matches!(
            c,
            CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
        )),
        "neither read nor created"
    );
    assert!(outcome.lock().unwrap().is_none());

    // Control: with SHA-256 (GNU format) the same name can be written and matches on
    // verification.
    let (job, _) = create_job(
        fs.clone(),
        vec![target(";readme.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    run(&job).unwrap();
}

/// In SFV, a name containing `\`, a newline or trailing whitespace could not be verified even if
/// written (`\` is a separator, a newline is a line break, and trailing whitespace is trimmed by
/// parsing), so it is refused before writing. These names can be written in the GNU format.
/// These names cannot be given locally (except a trailing full-width space) and arrive through
/// creation on a remote FS (#2627).
#[test]
fn create_refuses_sfv_names_with_backslash_newline_or_trailing_space() {
    for name in ["a\\b.txt", "a\nb.txt", "a.txt ", "a.txt\u{3000}"] {
        let fs = mock_with_files(&[(name, b"abc")]);
        let (job, outcome) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            ChecksumFormat::Sfv,
            ChecksumCreateMode::Combined {
                name: "out.sfv".to_string(),
            },
        );
        let err = run(&job).expect_err("it cannot be written in SFV");
        assert!(
            matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == name),
            "{name:?}: {err:?}"
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
            )),
            "{name:?}: neither read nor created"
        );
        assert!(outcome.lock().unwrap().is_none(), "{name:?}");

        // Control: with SHA-256 (GNU format) the same name can be written.
        let (job, _) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            ChecksumFormat::Sha256,
            ChecksumCreateMode::Combined {
                name: "out.sha256".to_string(),
            },
        );
        run(&job).unwrap_or_else(|e| panic!("{name:?}: {e:?}"));
    }
}

/// A file whose name contains `/` (possible on Google Drive) has no escape in any format and is
/// split as a separator during verification and cannot be restored, so it is refused before
/// writing in all 4 formats.
#[test]
fn create_refuses_names_with_a_slash_in_every_format() {
    let name = "a/b.txt";
    for format in ChecksumFormat::ALL {
        let fs = mock_with_files(&[(name, b"abc")]);
        let out = format!("out.{}", format.extension());
        let (job, outcome) = create_job(
            fs.clone(),
            vec![target(name, 3)],
            format,
            ChecksumCreateMode::Combined { name: out },
        );
        let err = run(&job).expect_err("`/` cannot be written in any format");
        assert!(
            matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == name),
            "{format:?}: {err:?}"
        );
        assert!(
            !fs.get_calls().iter().any(|c| matches!(
                c,
                CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
            )),
            "{format:?}: neither read nor created"
        );
        assert!(outcome.lock().unwrap().is_none(), "{format:?}");
    }
    // Even when creating per file, it is refused by the input name rather than the output name
    // (`a/b.txt.sha256`).
    let fs = mock_with_files(&[(name, b"abc")]);
    let (job, _) = create_job(
        fs.clone(),
        vec![target(name, 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    let err = run(&job).expect_err("it cannot be written per file either");
    assert!(
        matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == name),
        "{err:?}"
    );
}

/// It does not start on an FS that cannot guarantee exclusive new creation (SFTP / FTP / WebDAV /
/// S3 / cloud equivalents). There, `create_file` overwrites an existing item, so it could break
/// a same-named item that appeared during computation and delete it during cleanup.
#[test]
fn create_refuses_a_fs_without_exclusive_create() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    fs.set_exclusive_create_support(false);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    assert!(matches!(run(&job), Err(AppError::Unsupported)));
    let calls = fs.get_calls();
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            CallLog::OpenRead(_) | CallLog::CreateFile(..) | CallLog::OpenWrite(..)
        )),
        "neither read nor created: {calls:?}"
    );
    assert!(outcome.lock().unwrap().is_none());
}

/// The output name must be a single segment directly under the output destination.
#[test]
fn create_rejects_path_like_combined_name() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, _) = create_job(
        fs.clone(),
        vec![target("a.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: r"..\x.sha256".to_string(),
        },
    );
    let err = run(&job).expect_err("it is rejected");
    assert!(matches!(err, AppError::InvalidFileName(ref n) if n.to_string() == r"..\x.sha256"));
    assert_eq!(open_reads(&fs, &path("a.txt")), 0);
}

fn sums_line(algorithm: HashAlgorithm, data: &[u8], name: &str) -> String {
    format!("{} *{name}\n", hex(algorithm, data))
}

/// Match, mismatch, missing, unreadable and outside the base each become their own verdict.
#[test]
fn verify_reports_match_mismatch_missing_unreadable_unresolvable() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "ok.txt"),
        sums_line(HashAlgorithm::Sha256, b"something else", "bad.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "gone.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "locked.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "../x"),
    ]
    .concat();
    let fs = mock_with_files(&[
        ("ok.txt", b"abc"),
        ("bad.txt", b"abc"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    // locked.txt is in the listing but has no contents = unreadable.
    let mut listing = vec![
        file_item(DIR, "ok.txt", 3),
        file_item(DIR, "bad.txt", 3),
        file_item(DIR, "sums.sha256", sums.len() as u64),
    ];
    listing.push(file_item(DIR, "locked.txt", 3));
    fs.set_directory_listing(PathBuf::from(DIR), listing);

    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).expect("succeeds");

    let v = verdicts(&outcome);
    assert_eq!(v.len(), 5);
    assert_eq!(v[0], ChecksumVerdict::Match);
    assert_eq!(v[1], ChecksumVerdict::Mismatch);
    assert_eq!(v[2], ChecksumVerdict::Missing);
    assert!(matches!(v[3], ChecksumVerdict::Unreadable(_)), "{:?}", v[3]);
    assert_eq!(v[4], ChecksumVerdict::Unresolvable);
    let rows = outcome.lock().unwrap().rows.clone();
    assert_eq!(rows[2].line_no, 3);
    assert_eq!(rows[2].raw_path, "gone.txt");
    let sources = outcome.lock().unwrap().sources.clone();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].entries, 5);
    assert_eq!(sources[0].problem, None);
}

/// Names are resolved by name-key matching against the listing (case is folded).
#[test]
fn verify_resolves_names_by_listing_case_insensitively() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "A.TXT");
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// A row in a subfolder can be descended into and resolved with either `/` or `\`.
#[test]
fn verify_resolves_subdirectory_entries() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "sub/c.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", r"sub\c.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "c.txt/x"),
        sums_line(HashAlgorithm::Sha256, b"abc", "sub"),
    ]
    .concat();
    let fs = mock_with_files(&[("sums.sha256", sums.as_bytes())]);
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            dir_item(DIR, "sub"),
            file_item(DIR, "c.txt", 3),
            file_item(DIR, "sums.sha256", sums.len() as u64),
        ],
    );
    fs.set_read_data(PathBuf::from("C:/work/sub/c.txt"), b"abc".to_vec());
    fs.set_directory_listing(
        PathBuf::from("C:/work/sub"),
        vec![file_item("C:/work/sub", "c.txt", 3)],
    );
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![
            ChecksumVerdict::Match,
            ChecksumVerdict::Match,
            ChecksumVerdict::Missing,
            ChecksumVerdict::Missing,
        ],
        "a file in the middle, or a folder at the end, is missing"
    );
    let listed = fs
        .get_calls()
        .iter()
        .filter(|c| matches!(c, CallLog::ListDirectory(p) if p.as_path() == std::path::Path::new("C:/work/sub")))
        .count();
    assert_eq!(listed, 1, "the same folder is listed only once");
}

/// Even if the same file is referenced by rows of several algorithms, it is read only once.
#[test]
fn verify_hashes_a_shared_file_once() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Md5, b"abc", "a.txt"),
    ]
    .concat();
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.txt", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.txt", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![ChecksumVerdict::Match, ChecksumVerdict::Match]
    );
    assert_eq!(open_reads(&fs, &path("a.txt")), 1);
}

/// A checksum file with no readable rows is NoEntries, not "Mismatch" (broken rows are counted
/// separately).
#[test]
fn verify_unparseable_checksum_file_reports_no_entries_not_mismatch() {
    let sums = "garbage\nmore garbage\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    let out = outcome.lock().unwrap();
    assert!(out.rows.is_empty());
    assert_eq!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::NoEntries)
    );
    assert_eq!(out.sources[0].entries, 0);
    assert!(out.sources[0].unreadable_lines > 0);
}

/// With the extension `.sfv` (case-insensitive), it is read as CRC32 rows.
#[test]
fn verify_sfv_by_extension() {
    let sums = "; comment\na.txt 352441C2\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("X.SFV", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("X.SFV", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
    assert_eq!(
        outcome.lock().unwrap().rows[0].algorithm,
        HashAlgorithm::Crc32
    );
}

/// Even if the extension is not `.sfv`, if it cannot be read as GNU / BSD but can be read as SFV,
/// it is regarded as SFV (the name field of the creation dialog is free input, and an SFV can be
/// written out under the name `checksums.txt`).
#[test]
fn verify_sfv_content_without_the_sfv_extension() {
    let sums = "; comment\na.txt 352441C2\n";
    let fs = mock_with_files(&[("a.txt", b"abc"), ("checksums.txt", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs, vec![target("checksums.txt", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// When several items have the same name key (2 items differing only in case), the one that
/// matches the written name exactly is read. If it reverted to taking the first one, it would
/// check a different entity and report a mismatch.
#[test]
fn verify_prefers_the_exact_name_among_same_key_candidates() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    // Put `A.txt` (with different contents) at the head of the listing.
    let fs = mock_with_files(&[
        ("A.txt", b"other"),
        ("a.txt", b"abc"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    // A folder that does not distinguish case (OneDrive, Dropbox), so that both spellings are
    // candidates of one key. Without this the mock takes the pair as proof of a case-sensitive
    // folder, and only one candidate would ever reach the choice (#3395 self-review).
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::IgnoreCase);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
    assert_eq!(open_reads(&fs, &path("a.txt")), 1);
    assert_eq!(
        open_reads(&fs, &path("A.txt")),
        0,
        "the one with a different name is not read"
    );
}

/// If stopped midway through hashing, it exits with `OperationCancelled` and writes no result
/// (the UI decides whether to show the result dialog by `is_ok()`, but the contract that the
/// receptacle is empty is kept too).
#[test]
fn verify_cancelled_while_hashing_writes_no_outcome() {
    let sums = format!(
        "{}{}",
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Sha256, b"hello", "b.txt")
    );
    let fs = mock_with_files(&[
        ("a.txt", b"abc"),
        ("b.txt", b"hello"),
        ("sums.sha256", sums.as_bytes()),
    ]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    let cancel = AtomicBool::new(false);
    // Stop on the report that the 1st hash has begun.
    let on_progress = |info: &ProgressInfo| {
        if info.current_item_name == "a.txt" {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let err = run_with(&job, &cancel, &on_progress).expect_err("it is canceled");
    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(*outcome.lock().unwrap(), ChecksumVerifyOutcome::default());
    assert_eq!(
        open_reads(&fs, &path("b.txt")),
        0,
        "the next one is not read after stopping"
    );
}

/// If stopped before resolution, not even the checksum file is opened.
#[test]
fn verify_cancelled_before_resolution_reads_nothing() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    let err = run_with(&job, &AtomicBool::new(true), &|_| {}).expect_err("it is canceled");
    assert!(matches!(err, AppError::OperationCancelled));
    assert_eq!(*outcome.lock().unwrap(), ChecksumVerifyOutcome::default());
    assert_eq!(open_reads(&fs, &path("sums.sha256")), 0);
}

/// If there are 2 items with exactly the same name (Google Drive can list them), it cannot decide
/// which one to check. Taking the first would report a match or mismatch for an unrelated
/// entity, so it becomes `Ambiguous` without checking.
#[test]
fn verify_does_not_pick_one_of_several_exactly_named_items() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = MockFileSystem::new(vec![DIR]);
    // 2 items with the same name and different IDs (the path stands in for the id).
    let first = PathBuf::from(format!("{DIR}/id-1"));
    let second = PathBuf::from(format!("{DIR}/id-2"));
    fs.set_read_data(first.clone(), b"abc".to_vec());
    fs.set_read_data(second.clone(), b"other".to_vec());
    fs.set_read_data(path("sums.sha256"), sums.as_bytes().to_vec());
    let named = |p: &PathBuf, size| {
        FileItem::new(
            "a.txt".to_string(),
            p.clone(),
            FileType::File,
            size,
            None,
            0,
        )
    };
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            named(&first, 3),
            named(&second, 5),
            file_item(DIR, "sums.sha256", sums.len() as u64),
        ],
    );
    let fs = Arc::new(fs);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Ambiguous]);
    assert_eq!(open_reads(&fs, &first), 0, "neither is read");
    assert_eq!(open_reads(&fs, &second), 0, "neither is read");
}

/// Files whose names contain `\` (possible on Google Drive / SFTP) are created together with
/// SHA-256, and verifying them as is gives a match. The creating side adds the GNU escape, and
/// the verifying side does not read it as a separator.
#[test]
fn verify_round_trips_a_name_containing_a_backslash() {
    let name = "a\\b.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-backslash"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    assert!(
        document.starts_with('\\'),
        "written with the GNU escape: {document}"
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// Files whose names have `:` as the 2nd character (possible on SFTP and others) are created
/// together with SHA-256, and verifying them as is gives a match. They are not mistaken for a
/// drive specification (`C:\`, `C:/`) and turned into "Cannot resolve location".
#[test]
fn verify_round_trips_a_name_with_a_colon_second() {
    let name = "x:y.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-colon"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// A file whose name ends in CR (possible on SFTP / Google Drive) is created with SHA-256, and
/// verifying it as is gives a match (#2645). If the CR were written raw, parsing would drop the
/// name's CR as a CRLF line ending and the result would be "Missing".
#[test]
fn verify_round_trips_a_name_ending_in_cr() {
    let name = "a.txt\r";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-cr"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format_document(
        ChecksumFormat::Sha256,
        &[(name.to_string(), hex(HashAlgorithm::Sha256, b"abc"))],
    );
    assert!(
        document.starts_with('\\') && !document.contains('\r'),
        "CR is written as `\\r` with a leading `\\` on the line: {document:?}"
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// It reads the line that `sha256sum --tag` writes for a file whose name contains `\`
/// (`\SHA256 (a\\b.txt) = …`, the form measured with coreutils 8.32), and checks it without
/// reading the name's `\` as a separator, giving a match.
#[test]
fn verify_reads_an_escaped_bsd_tagged_line() {
    let name = "a\\b.txt";
    let fs = MockFileSystem::new(vec![DIR]);
    let item_path = PathBuf::from(format!("{DIR}/id-backslash"));
    fs.set_read_data(item_path.clone(), b"abc".to_vec());
    let document = format!(
        "\\SHA256 (a\\\\b.txt) = {}\n",
        hex(HashAlgorithm::Sha256, b"abc")
    );
    fs.set_read_data(path("sums.sha256"), document.as_bytes().to_vec());
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            FileItem::new(
                name.to_string(),
                item_path.clone(),
                FileType::File,
                3,
                None,
                0,
            ),
            file_item(DIR, "sums.sha256", document.len() as u64),
        ],
    );
    let (job, outcome) = verify_job(
        Arc::new(fs),
        vec![target("sums.sha256", document.len() as u64)],
    );
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Match]);
}

/// A checksum file over the limit is not read and becomes TooLarge (the other sources continue).
#[test]
fn verify_too_large_checksum_file() {
    let big = vec![b'0'; MAX_CHECKSUM_FILE_BYTES as usize + 1];
    let ok = sums_line(HashAlgorithm::Sha256, b"abc", "a.txt");
    let fs = mock_with_files(&[
        ("a.txt", b"abc"),
        ("big.sha256", &big),
        ("ok.sha256", ok.as_bytes()),
    ]);
    let (job, outcome) = verify_job(
        fs,
        vec![
            target("big.sha256", big.len() as u64),
            target("ok.sha256", ok.len() as u64),
        ],
    );
    run(&job).unwrap();
    let out = outcome.lock().unwrap();
    assert_eq!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::TooLarge)
    );
    assert_eq!(out.sources[1].problem, None);
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0].source_name, "ok.sha256");
    assert_eq!(out.rows[0].verdict, ChecksumVerdict::Match);
}

/// When the checksum file itself cannot be opened, it is ReadFailed (the job does not fail).
#[test]
fn verify_unreadable_checksum_file_is_reported_not_raised() {
    let fs = mock_with_files(&[("a.txt", b"abc")]);
    let (job, outcome) = verify_job(fs, vec![target("missing.sha256", 10)]);
    run(&job).expect("it is not made a failure");
    let out = outcome.lock().unwrap();
    assert!(matches!(
        out.sources[0].problem,
        Some(ChecksumSourceProblem::ReadFailed(_))
    ));
}

/// Passing the creation job's output through the verification job matches every item (the format
/// and the parsing mesh).
#[test]
fn create_then_verify_round_trip() {
    for format in ChecksumFormat::ALL {
        let fs = mock_with_files(&[("a.txt", b"abc"), ("b.bin", b"hello world")]);
        let name = format!("out.{}", format.extension());
        let (create, _) = create_job(
            fs.clone(),
            vec![target("a.txt", 3), target("b.bin", 11)],
            format,
            ChecksumCreateMode::Combined { name: name.clone() },
        );
        run(&create).unwrap();

        // Put what was written back onto the mock as an entity that can be read back.
        let body = fs.get_write_data(&path(&name)).unwrap();
        fs.set_read_data(path(&name), body.clone());
        fs.set_directory_listing(
            PathBuf::from(DIR),
            vec![
                file_item(DIR, "a.txt", 3),
                file_item(DIR, "b.bin", 11),
                file_item(DIR, &name, body.len() as u64),
            ],
        );

        let (verify, outcome) = verify_job(fs, vec![target(&name, body.len() as u64)]);
        run(&verify).unwrap();
        assert_eq!(
            verdicts(&outcome),
            vec![ChecksumVerdict::Match, ChecksumVerdict::Match],
            "{format:?}"
        );
    }
}

/// A row whose middle or end is a link is not followed and becomes "Cannot resolve location"
/// (#2634). A link can point outside the base folder even if its literal form looks innocent. A
/// reparse point whose contents can be read transparently (deduplication) is read as an entity.
///
/// Fails when: the link check is removed (everything is Match), the decision is made by
/// attributes alone (an SFTP-style `Symlink` + attribute 0 is Match), or even transparent tags
/// are rejected (`dedup.txt` is Unresolvable).
#[test]
fn verify_does_not_follow_links_inside_the_base() {
    const REPARSE: u32 = 0x400;
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "a.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "link/x.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "link.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "sftp_link.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "dedup.txt"),
    ]
    .concat();
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    let item = |name: &str, file_type: FileType, attributes: u32, tag: u32| {
        FileItem::new(name.to_string(), path(name), file_type, 3, None, attributes)
            .with_reparse_tag(tag)
    };
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            file_item(DIR, "a.txt", 3),
            file_item(DIR, "sums.sha256", sums.len() as u64),
            // A local junction is enumerated as `Directory` + the reparse attribute.
            item("link", FileType::Directory, REPARSE | 0x10, 0xA000_0003),
            item("link.txt", FileType::Symlink, REPARSE | 0x20, 0xA000_000C),
            // An SFTP / FTP link is `Symlink` + attribute 0.
            item("sftp_link.txt", FileType::Symlink, 0, 0),
            item("dedup.txt", FileType::File, REPARSE | 0x20, 0x8000_0013),
        ],
    );
    // Place contents that would match if followed.
    fs.set_directory_listing(
        PathBuf::from("C:/work/link"),
        vec![file_item("C:/work/link", "x.txt", 3)],
    );
    for p in [
        "C:/work/link/x.txt",
        "C:/work/link.txt",
        "C:/work/sftp_link.txt",
        "C:/work/dedup.txt",
    ] {
        fs.set_read_data(PathBuf::from(p), b"abc".to_vec());
    }

    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![
            ChecksumVerdict::Match,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Unresolvable,
            ChecksumVerdict::Match,
        ]
    );
    let listed_link = fs.get_calls().iter().any(|c| {
        matches!(c, CallLog::ListDirectory(p) if p.as_path() == std::path::Path::new("C:/work/link"))
    });
    assert!(!listed_link, "it does not descend into a link folder");
    for p in [
        "C:/work/link/x.txt",
        "C:/work/link.txt",
        "C:/work/sftp_link.txt",
    ] {
        assert_eq!(open_reads(&fs, &PathBuf::from(p)), 0, "{p} is not read");
    }
}

/// On the real local FS, it does not read files outside the base that lie beyond a junction (and,
/// where it can be created, a file symbolic link) (#2634). It verifies not the mock's attributes
/// but whether the enumeration actually returns the link that way.
///
/// Fails when: the guard does not work against the form in which the local listing returns the
/// link (`j/a.txt` is Match).
#[test]
fn verify_does_not_follow_a_real_junction_or_symlink() {
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    use crate::tests::links::{make_junction, try_file_symlink};

    let tmp = tempfile::TempDir::new().unwrap();
    let base = tmp.path().join("base");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&base).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("a.txt"), b"abc").unwrap();
    std::fs::write(base.join("own.txt"), b"abc").unwrap();
    make_junction(&base.join("j"), &outside);
    let has_symlink = try_file_symlink(&base.join("s.txt"), &outside.join("a.txt"));

    let mut lines = vec![
        sums_line(HashAlgorithm::Sha256, b"abc", "own.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "j/a.txt"),
    ];
    if has_symlink {
        lines.push(sums_line(HashAlgorithm::Sha256, b"abc", "s.txt"));
    }
    let sums = lines.concat();
    std::fs::write(base.join("sums.sha256"), sums.as_bytes()).unwrap();

    let outcome = Arc::new(Mutex::new(ChecksumVerifyOutcome::default()));
    let job = VerifyChecksumJob {
        sources: vec![HashTarget {
            path: base.join("sums.sha256"),
            name: "sums.sha256".to_string(),
            size: sums.len() as u64,
        }],
        fs: Arc::new(LocalFileSystem::new()),
        base_dir: base.clone(),
        ansi: crate::application::preview::TextEncoding::Windows1252,
        outcome: outcome.clone(),
    };
    run(&job).unwrap();

    let mut expected = vec![ChecksumVerdict::Match, ChecksumVerdict::Unresolvable];
    if has_symlink {
        expected.push(ChecksumVerdict::Unresolvable);
    }
    assert_eq!(verdicts(&outcome), expected);
}

// ---- Names that differ only in case, per folder (#3395) ----

use crate::domain::file_system::NameEquivalence;

/// Combined output `A.sha256` next to an existing `a.sha256` in a case-sensitive folder.
///
/// Fails when: the output name is folded by the rule of the whole FS and refused as taken.
#[test]
fn create_in_a_case_sensitive_folder_ignores_a_case_variant() {
    let fs = mock_with_files(&[("x.txt", b"abc"), ("a.sha256", b"old")]);
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::Exact);
    let (job, _outcome) = create_job(
        fs.clone(),
        vec![target("x.txt", 3)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::Combined {
            name: "A.sha256".to_string(),
        },
    );
    run(&job).expect("A.sha256 is another file");
    assert!(fs.get_write_data(&path("A.sha256")).is_some());
    assert!(
        fs.get_write_data(&path("a.sha256")).is_none(),
        "the existing one is not rewritten"
    );
}

/// Per-file outputs of `A.txt` and `a.txt` in a case-sensitive folder.
///
/// Fails when: the outputs `A.txt.sha256` and `a.txt.sha256` are seen as a duplicate of each other.
#[test]
fn create_per_file_in_a_case_sensitive_folder_keeps_case_variant_outputs_apart() {
    let fs = mock_with_files(&[("A.txt", b"abc"), ("a.txt", b"hello")]);
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::Exact);
    let (job, outcome) = create_job(
        fs.clone(),
        vec![target("A.txt", 3), target("a.txt", 5)],
        ChecksumFormat::Sha256,
        ChecksumCreateMode::PerFile,
    );
    run(&job).expect("two different names");
    assert_eq!(
        outcome.lock().unwrap().as_ref().unwrap().written,
        vec![path("A.txt.sha256"), path("a.txt.sha256")]
    );
}

/// A row naming `A.txt` where only `a.txt` exists, in a case-sensitive folder.
///
/// Fails when: the row is matched to `a.txt` (a Match or a read of the other file) instead of
/// being reported as missing.
#[test]
fn verify_in_a_case_sensitive_folder_reports_a_missing_name_as_missing() {
    let sums = sums_line(HashAlgorithm::Sha256, b"abc", "A.txt");
    let fs = mock_with_files(&[("a.txt", b"abc"), ("sums.sha256", sums.as_bytes())]);
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::Exact);
    let (job, outcome) = verify_job(fs.clone(), vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(verdicts(&outcome), vec![ChecksumVerdict::Missing]);
    assert_eq!(open_reads(&fs, &path("a.txt")), 0, "a.txt is not opened");
}

/// The base folder is ordinary (`SUB` finds `sub`), the subfolder is case-sensitive.
///
/// Fails when: one rule is used for the whole descent: `SUB` is not found (exact everywhere), or
/// `A.txt` is matched to `a.txt` inside `sub` (ignore-case everywhere).
#[test]
fn verify_decides_the_rule_per_folder_of_a_relative_path() {
    let sums = [
        sums_line(HashAlgorithm::Sha256, b"abc", "SUB/A.txt"),
        sums_line(HashAlgorithm::Sha256, b"abc", "SUB/a.txt"),
    ]
    .concat();
    let fs = mock_with_files(&[("sums.sha256", sums.as_bytes())]);
    fs.set_directory_listing(
        PathBuf::from(DIR),
        vec![
            dir_item(DIR, "sub"),
            file_item(DIR, "sums.sha256", sums.len() as u64),
        ],
    );
    fs.set_directory_listing(
        PathBuf::from("C:/work/sub"),
        vec![file_item("C:/work/sub", "a.txt", 3)],
    );
    fs.set_read_data(PathBuf::from("C:/work/sub/a.txt"), b"abc".to_vec());
    fs.set_name_equivalence_in(PathBuf::from(DIR), NameEquivalence::IgnoreCase);
    fs.set_name_equivalence_in(PathBuf::from("C:/work/sub"), NameEquivalence::Exact);
    let (job, outcome) = verify_job(fs, vec![target("sums.sha256", sums.len() as u64)]);
    run(&job).unwrap();
    assert_eq!(
        verdicts(&outcome),
        vec![ChecksumVerdict::Missing, ChecksumVerdict::Match]
    );
}
