//! Transfers into an archive (ZIP) (#1477) — connects `cross_fs_copy_items` / `MoveJob` to the real
//! `ArchiveFileSystem`.
//!
//! An archive can only be changed by a single rewrite. By bracketing the transfer job with a write
//! batch, these tests guarantee that the rewrite happens once no matter how many items are carried,
//! and that the archive is left unchanged if the transfer fails.

use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferSource, cross_fs_copy_items};
use crate::domain::archive_provider::ArchiveProvider;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileSystem, ProgressInfo};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::zip_edit::tests::replace_count;
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, GetItemStep, MockFileSystem};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, content) in entries {
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file(*name, options).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap();
}

fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
    let mut all: Vec<(String, Vec<u8>)> = (0..archive.len())
        .map(|i| {
            let mut f = archive.by_index(i).unwrap();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            (f.name().unwrap().to_string(), data)
        })
        .collect();
    all.sort();
    all
}

fn archive_fs(zip: &Path) -> Arc<ArchiveFileSystem> {
    Arc::new(ArchiveFileSystem::new(
        zip.to_path_buf(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    ))
}

fn write_local(path: &Path, content: &[u8], modified: Option<SystemTime>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    if let Some(t) = modified {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
}

type CopyRun = (
    Vec<super::super::ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
);

fn copy_into_archive(srcs: Vec<PathBuf>, dest: &Arc<ArchiveFileSystem>) -> CopyRun {
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::new(),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        true,
        None,
        None,
    )
}

#[test]
fn copy_into_zip_rewrites_the_archive_once() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("dest.zip");
    make_zip(&zip, &[("keep.txt", b"keep")]);

    // The source's modification time (an even number of seconds, which fits DOS's 2-second precision).
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let src = dir.path().join("src");
    for (name, body) in [("a.txt", "AAA"), ("b.txt", "BBB"), ("c.txt", "CCC")] {
        write_local(&src.join(name), body.as_bytes(), Some(stamp));
    }
    write_local(&src.join("sub").join("s1.txt"), b"S1", Some(stamp));
    write_local(&src.join("sub").join("s2.txt"), b"S2", Some(stamp));

    let dest = archive_fs(&zip);
    let (outcomes, _, result) = copy_into_archive(
        vec![
            src.join("a.txt"),
            src.join("b.txt"),
            src.join("c.txt"),
            src.join("sub"),
        ],
        &dest,
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(outcomes.len(), 4);
    assert_eq!(
        replace_count(&zip),
        1,
        "fails if the archive is rewritten per item"
    );

    let all = read_all(&zip);
    for (name, body) in [
        ("keep.txt", "keep"),
        ("a.txt", "AAA"),
        ("b.txt", "BBB"),
        ("c.txt", "CCC"),
        ("sub/s1.txt", "S1"),
        ("sub/s2.txt", "S2"),
    ] {
        assert!(
            all.contains(&(name.to_string(), body.as_bytes().to_vec())),
            "{name} is missing: {:?}",
            all.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
    }

    // The modification time matches the source (DOS date-time has 2-second precision and is local
    // wall-clock time).
    let entries = ZipArchiveProvider::with_code_page(932)
        .list_entries(&zip, None)
        .unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "sub/s1.txt", "sub/s2.txt"] {
        let got = entries
            .iter()
            .find(|e| e.path == name)
            .unwrap_or_else(|| panic!("{name}"))
            .last_modified
            .unwrap();
        let diff = got
            .duration_since(stamp)
            .unwrap_or_else(|e| e.duration())
            .as_secs();
        assert!(
            diff <= 2,
            "{name}: differs from the source by {diff} seconds"
        );
    }
}

#[test]
fn overwriting_an_existing_entry_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("dest.zip");
    make_zip(&zip, &[("a.txt", b"old"), ("z.txt", b"z")]);
    let src = dir.path().join("src");
    write_local(&src.join("a.txt"), b"new content", None);

    let dest = archive_fs(&zip);
    let (_, _, result) = copy_into_archive(vec![src.join("a.txt")], &dest);
    assert!(result.is_ok(), "{result:?}");

    let all = read_all(&zip);
    assert_eq!(all.iter().filter(|(n, _)| n == "a.txt").count(), 1);
    assert!(all.contains(&("a.txt".to_string(), b"new content".to_vec())));
    assert!(all.contains(&("z.txt".to_string(), b"z".to_vec())));
}

#[test]
fn an_encrypted_zip_refuses_the_batch_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("enc.zip");
    {
        let mut writer = zip::ZipWriter::new(File::create(&zip).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .with_aes_encryption(zip::AesMode::Aes256, "pw");
        writer.start_file("x.txt", options).unwrap();
        writer.write_all(b"secret").unwrap();
        writer.finish().unwrap();
    }
    let before = std::fs::read(&zip).unwrap();
    let src = dir.path().join("src");
    write_local(&src.join("a.txt"), b"AAA", None);

    let dest = archive_fs(&zip);
    // `begin` itself refuses.
    let w = dest.as_writable().unwrap();
    match w.begin_write_batch() {
        Err(AppError::ArchiveError(detail)) => {
            assert_eq!(
                detail,
                ErrorDetail::key("error-detail-archive-write-encrypted")
            );
        }
        other => panic!("expected an Err refusing the encrypted archive: {other:?}"),
    }

    let (outcomes, unfinished, result) = copy_into_archive(vec![src.join("a.txt")], &dest);
    assert!(
        matches!(result, Err(AppError::ArchiveError(_))),
        "{result:?}"
    );
    assert!(outcomes.is_empty());
    assert!(unfinished.is_empty());
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert_eq!(replace_count(&zip), 0);
}

#[test]
fn move_from_zip_to_local_deletes_the_entries_from_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("src.zip");
    make_zip(
        &zip,
        &[("a.txt", b"AAA"), ("b.txt", b"BBB"), ("c.txt", b"CCC")],
    );
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: ["a.txt", "b.txt"]
            .iter()
            .map(|n| TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: PathBuf::from(n),
                name: n.to_string(),
                fs: src_fs.clone(),
                rel_dir: Vec::new(),
            })
            .collect(),
        dest: out.clone(),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).unwrap();

    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"AAA");
    assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"BBB");
    assert_eq!(
        read_all(&zip),
        vec![("c.txt".to_string(), b"CCC".to_vec())],
        "the moved items have not disappeared from the archive"
    );
}

/// Runs `MoveJob` once and returns the result (specifies the source FS, destination FS and
/// destination directory).
fn run_move(
    items: Vec<(PathBuf, Arc<dyn FileSystem>)>,
    dest: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: items
            .into_iter()
            .map(|(path, fs)| TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path,
                fs,
                rel_dir: Vec::new(),
            })
            .collect(),
        dest,
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// Moving the archive itself (or a folder containing it) into that archive makes the physical
/// archive disappear after the archive is committed. It must refuse without writing anything, and
/// the archive must remain intact.
#[test]
fn move_of_the_archive_itself_into_it_is_refused_and_the_archive_survives() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let zip = work.join("a.zip");
    make_zip(&zip, &[("x.txt", b"XXX")]);
    let before = std::fs::read(&zip).unwrap();

    let local: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    for src in [zip.clone(), work.clone()] {
        let dest_fs: Arc<dyn FileSystem> = archive_fs(&zip);
        let result = run_move(vec![(src.clone(), local.clone())], PathBuf::new(), dest_fs);
        assert!(
            matches!(
                &result,
                Err(AppError::ArchiveError(detail))
                    if *detail == ErrorDetail::key("error-detail-archive-move-into-itself")
            ),
            "{}: {result:?}",
            src.display()
        );
        assert!(
            zip.exists(),
            "{}: the physical archive disappeared",
            src.display()
        );
        assert_eq!(std::fs::read(&zip).unwrap(), before);
    }
    assert_eq!(replace_count(&zip), 0);
}

/// Opens the same zip in two instances (both panes) and moves the root `a.txt` to the same root.
/// Deleting it as the source after writing itself would delete the only entry. It must refuse and
/// the contents must remain.
#[test]
fn self_move_across_two_instances_of_the_same_archive_keeps_the_entry() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("a.zip");
    make_zip(&zip, &[("a.txt", b"AAA"), ("b.txt", b"BBB")]);
    let before = std::fs::read(&zip).unwrap();

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let dest_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let result = run_move(
        vec![(PathBuf::from("a.txt"), src_fs)],
        PathBuf::new(),
        dest_fs,
    );
    assert!(
        matches!(
            &result,
            Err(AppError::ArchiveError(detail))
                if *detail == ErrorDetail::key("error-detail-move-onto-itself")
        ),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&zip).unwrap(), before);
    assert_eq!(
        read_all(&zip),
        vec![
            ("a.txt".to_string(), b"AAA".to_vec()),
            ("b.txt".to_string(), b"BBB".to_vec())
        ]
    );
}

// --- A missing destination of a copy / move out of an archive (#3098) ---

fn zip_sources(src_fs: &Arc<dyn FileSystem>, names: &[&str]) -> Vec<TransferSource> {
    names
        .iter()
        .map(|n| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(n),
            name: n.to_string(),
            fs: src_fs.clone(),
            rel_dir: Vec::new(),
        })
        .collect()
}

/// Runs `CopyJob` once with an always-overwrite delegate.
fn run_copy(
    items: Vec<TransferSource>,
    dest: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> Result<(), AppError> {
    run_copy_with_report(items, dest, dest_fs).0
}

/// [`run_copy`] that also returns the transfer report the job wrote.
fn run_copy_with_report(
    items: Vec<TransferSource>,
    dest: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
) -> (
    Result<(), AppError>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let job = CopyJob {
        probe_sources: Vec::new(),
        items,
        dest,
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let result = job.execute(&ctx);
    (result, ctx.transfer_report.take())
}

/// Taking items out of an open archive into a folder that does not exist creates it with its
/// parents and lands the items (#3098). Without the creation the streaming copy writes into a
/// missing folder and fails with os error 3.
#[test]
fn copy_from_zip_into_a_missing_folder_creates_it_with_its_parents() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("src.zip");
    make_zip(&zip, &[("a.txt", b"AAA"), ("d/inner.txt", b"III")]);
    let out = dir.path().join("new").join("sub");

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let result = run_copy(
        zip_sources(&src_fs, &["a.txt", "d"]),
        out.clone(),
        Arc::new(LocalFileSystem::new()),
    );

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"AAA");
    assert_eq!(
        std::fs::read(out.join("d").join("inner.txt")).unwrap(),
        b"III"
    );
}

/// The same for a move out of a writable archive (#3098): the item lands in the created folder and
/// leaves the archive.
#[test]
fn move_from_zip_into_a_missing_folder_creates_it() {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("src.zip");
    make_zip(&zip, &[("a.txt", b"AAA"), ("c.txt", b"CCC")]);
    let out = dir.path().join("new").join("sub");

    let src_fs: Arc<dyn FileSystem> = archive_fs(&zip);
    let result = run_move(
        vec![(PathBuf::from("a.txt"), src_fs)],
        out.clone(),
        Arc::new(LocalFileSystem::new()),
    );

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"AAA");
    assert_eq!(read_all(&zip), vec![("c.txt".to_string(), b"CCC".to_vec())]);
}

/// Runs one copy of `a.txt` out of one zip and `b.txt` out of another (two streaming groups) into
/// `C:\dst` on a mock destination. Returns the destination's `create_dir` calls, the result and the
/// transfer report. The test prepares how `get_item(C:\dst)` and `create_dir` answer.
fn copy_from_zips_into_mock_dst(
    dest: &Arc<MockFileSystem>,
) -> (
    Vec<CallLog>,
    Result<(), AppError>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let dir = tempfile::tempdir().unwrap();
    let zip_a = dir.path().join("a.zip");
    let zip_b = dir.path().join("b.zip");
    make_zip(&zip_a, &[("a.txt", b"AAA")]);
    make_zip(&zip_b, &[("b.txt", b"BBB")]);
    let fs_a: Arc<dyn FileSystem> = archive_fs(&zip_a);
    let fs_b: Arc<dyn FileSystem> = archive_fs(&zip_b);
    let mut items = zip_sources(&fs_a, &["a.txt"]);
    items.extend(zip_sources(&fs_b, &["b.txt"]));
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let (result, report) = run_copy_with_report(items, PathBuf::from("C:\\dst"), dest_fs);
    let calls = dest
        .get_calls()
        .into_iter()
        .filter(|c| matches!(c, CallLog::CreateDir(..)))
        .collect();
    (calls, result, report)
}

fn copy_from_zip_into_mock_dst(dest: &Arc<MockFileSystem>) -> Vec<CallLog> {
    copy_from_zips_into_mock_dst(dest).0
}

/// An existing destination (the mock answers `Ok` for `C:\dst`) gets no `create_dir` (#3098) —
/// fails if the destination is created unconditionally.
#[test]
fn copy_from_zip_into_an_existing_folder_does_not_create_it_again() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    dest.dir_paths
        .lock()
        .unwrap()
        .push(PathBuf::from("C:\\dst"));

    let calls = copy_from_zip_into_mock_dst(&dest);

    assert!(calls.is_empty(), "{calls:?}");
}

/// A certainly absent destination (`PathNotFound`) is created exactly once per job, even for two
/// streaming groups (#3098). The lookup is scripted to say "absent" twice, so it fails if each
/// group checks and creates again.
#[test]
fn copy_from_zip_into_a_certainly_absent_folder_creates_it_once() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    dest.script_get_item(
        PathBuf::from("C:\\dst"),
        vec![GetItemStep::NotFound, GetItemStep::NotFound],
    );

    let calls = copy_from_zip_into_mock_dst(&dest);

    assert_eq!(
        calls,
        vec![CallLog::CreateDir(PathBuf::from("C:\\"), "dst".to_string())]
    );
}

/// A lookup that cannot decide (an error other than `PathNotFound`) creates nothing and leaves the
/// outcome to the write, as for links (#3097 / #3098) — fails if the check is widened to any error.
#[test]
fn an_undecided_destination_lookup_creates_nothing_before_the_copy() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    dest.script_get_item(
        PathBuf::from("C:\\dst"),
        vec![GetItemStep::Fail("lookup failed".to_string())],
    );

    let calls = copy_from_zip_into_mock_dst(&dest);

    assert!(calls.is_empty(), "{calls:?}");
}

/// A failure to create the missing destination stops the job and lists every item as not
/// attempted, so the completion list still offers the retry (#2638 / #3098) — fails if the
/// creation sits after the point where the group is counted as started (its items would vanish
/// from the report).
#[test]
fn a_failure_to_create_the_destination_lists_the_items_as_not_attempted() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    dest.script_get_item(PathBuf::from("C:\\dst"), vec![GetItemStep::NotFound]);
    dest.create_dir_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\dst"), || {
            AppError::Unknown("access denied".to_string().into())
        });

    let (calls, result, report) = copy_from_zips_into_mock_dst(&dest);

    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(result.is_err(), "the job stops on the creation failure");
    let report = report.expect("the report is written on failure too");
    let mut rows: Vec<(&str, bool)> = report
        .unfinished
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                matches!(
                    r.kind,
                    crate::domain::file_system::UnfinishedKind::NotAttempted
                ),
            )
        })
        .collect();
    rows.sort();
    assert_eq!(rows, vec![("a.txt", true), ("b.txt", true)]);
}
