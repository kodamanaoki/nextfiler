use super::*;
use crate::domain::FileSystem;
use crate::infrastructure::zip_edit::tests::replace_count;
use crate::infrastructure::zip_provider::ZipArchiveProvider;
use crate::tests::mocks::MockArchiveProvider;
use std::os::windows::fs::OpenOptionsExt;
use zip::CompressionMethod;
use zip::write::{ExtendedFileOptions, FileOptions};

fn make_zip(path: &Path, entries: &[(&str, Option<&[u8]>)]) {
    let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
    for (name, content) in entries {
        let options = FileOptions::<ExtendedFileOptions>::default()
            .compression_method(CompressionMethod::Deflated);
        match content {
            Some(c) => {
                writer.start_file(*name, options).unwrap();
                writer.write_all(c).unwrap();
            }
            None => writer.add_directory(*name, options).unwrap(),
        }
    }
    writer.finish().unwrap();
}

/// Returns the (name, contents) pairs of the archive in name order. Directory names have a
/// trailing `/`.
fn read_all(path: &Path) -> Vec<(String, Vec<u8>)> {
    use std::io::Read;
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

fn names(path: &Path) -> Vec<String> {
    read_all(path).into_iter().map(|(n, _)| n).collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    zip: PathBuf,
    fs: ArchiveFileSystem,
}

fn fixture(entries: &[(&str, Option<&[u8]>)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let zip = dir.path().join("test.zip");
    make_zip(&zip, entries);
    let fs = ArchiveFileSystem::new(
        zip.clone(),
        Arc::new(ZipArchiveProvider::with_code_page(932)),
    );
    Fixture { _dir: dir, zip, fs }
}

fn writable(f: &Fixture) -> &dyn WritableFileSystem {
    f.fs.as_writable().expect("a physical zip is writable")
}

fn write_through(w: &dyn WritableFileSystem, path: &str, data: &[u8], flush: bool) {
    let mut writer = w.open_write(Path::new(path), None, None, None).unwrap();
    writer.write_all(data).unwrap();
    if flush {
        writer.flush().unwrap();
    }
}

#[test]
fn a_physical_zip_is_writable_and_nested_or_non_zip_archives_are_not() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    assert!(f.fs.as_writable().is_some());

    // Nested (a temporary copy): one with a guard is read-only even if it is a ZIP.
    let nested = ArchiveFileSystem::with_temp_guards(
        f.zip.clone(),
        Arc::new(ZipArchiveProvider::default()),
        vec![tempfile::tempdir().unwrap()],
    );
    assert!(nested.as_writable().is_none());

    // A format that has no editor.
    let other = ArchiveFileSystem::new(f.zip.clone(), Arc::new(MockArchiveProvider));
    assert!(other.as_writable().is_none());
}

#[test]
fn leading_slash_paths_are_normalized() {
    let f = fixture(&[("a.txt", Some(b"a")), ("d/b.txt", Some(b"b"))]);
    assert!(f.fs.exists(Path::new("/a.txt")));
    assert!(f.fs.exists(Path::new("d\\b.txt")));
    assert_eq!(f.fs.get_item(Path::new("\\a.txt")).unwrap().name, "a.txt");
    // The returned path has the same form as `list_directory` (no leading `/`).
    assert_eq!(
        f.fs.get_item(Path::new("/d/b.txt")).unwrap().path,
        PathBuf::from("d/b.txt")
    );
    // The creating side goes through the same entry point: it finds a collision even with a
    // parent that has a leading `/`.
    let w = writable(&f);
    assert!(matches!(
        w.create_file(Path::new("/"), "a.txt", None),
        Err(AppError::AlreadyExists(_))
    ));
}

/// The reading side can also look up a path with a leading `/` (found in the real-machine
/// verification of #1477). The destination of a transfer is assembled as `"/name"` by
/// `join_child("", name)`, and stays in that form in the Undo record of a move — Undo reads it as
/// the source, so unless the reading side strips it, it failed with `entry not found: /y.txt`.
#[test]
fn reads_accept_the_leading_slash_form_recorded_by_transfers() {
    use std::io::Read;
    let f = fixture(&[("y.txt", Some(b"Y")), ("d/b.txt", Some(b"b"))]);
    let mut body = Vec::new();
    f.fs.open_read(Path::new("/y.txt"))
        .unwrap()
        .read_to_end(&mut body)
        .unwrap();
    assert_eq!(body, b"Y");

    let mut bounded = Vec::new();
    f.fs.open_read_bounded(Path::new("/y.txt"), 16, None)
        .unwrap()
        .read_to_end(&mut bounded)
        .unwrap();
    assert_eq!(bounded, b"Y");

    let mut many = Vec::new();
    f.fs.read_many_bounded(&[Path::new("/d/b.txt")], 16, None, &mut |_, r| {
        many.push(r.unwrap())
    });
    assert_eq!(many, vec![b"b".to_vec()]);

    let mut listed = crate::domain::file_system::VecSink::default();
    f.fs.list_directory(Path::new("/d"), &mut listed, None)
        .unwrap();
    assert!(listed.items.iter().any(|i| i.name == "b.txt"));
}

#[test]
fn a_writer_dropped_without_flush_changes_nothing() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&f.zip).unwrap();
    write_through(writable(&f), "new.txt", b"partial", false);
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);

    // Even during a batch, a write that was not flushed does not go into the commit.
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    write_through(w, "new.txt", b"partial", false);
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
}

#[test]
fn flush_outside_a_batch_commits_immediately() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let mut writer = w
        .open_write(Path::new("new.txt"), None, None, None)
        .unwrap();
    writer.write_all(b"hello").unwrap();
    assert_eq!(replace_count(&f.zip), 0, "nothing changes before flush");
    writer.flush().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(read_all(&f.zip).contains(&("new.txt".to_string(), b"hello".to_vec())));
    drop(writer);
    assert_eq!(replace_count(&f.zip), 1, "drop does not rewrite");
}

#[test]
fn flush_error_outside_a_batch_is_returned_from_flush() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    // A kind mismatch is checked before opening (it reads the archive), so the exclusive hold
    // comes after the writer is opened.
    let mut writer = w
        .open_write(Path::new("new.txt"), None, None, None)
        .unwrap();
    writer.write_all(b"x").unwrap();
    let hold = File::options()
        .read(true)
        .share_mode(0)
        .open(&f.zip)
        .unwrap();
    assert!(writer.flush().is_err());
    drop(hold);
    assert_eq!(names(&f.zip), vec!["a.txt"]);
}

#[test]
fn delete_rename_duplicate_create_dir_create_file_apply_once_each() {
    let f = fixture(&[
        ("a.txt", Some(b"a")),
        ("d/b.txt", Some(b"b")),
        ("old.txt", Some(b"o")),
    ]);
    let w = writable(&f);

    assert_eq!(
        w.create_dir(Path::new(""), "newdir", None).unwrap(),
        PathBuf::from("newdir")
    );
    assert_eq!(replace_count(&f.zip), 1);
    assert!(matches!(
        w.create_dir(Path::new(""), "newdir", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert_eq!(replace_count(&f.zip), 1, "a failure does not rewrite");

    assert_eq!(
        w.create_file(Path::new("newdir"), "e.txt", None).unwrap(),
        PathBuf::from("newdir/e.txt")
    );
    assert_eq!(replace_count(&f.zip), 2);

    w.rename(Path::new("old.txt"), "renamed.txt", None).unwrap();
    assert_eq!(replace_count(&f.zip), 3);

    let (dup, result) = w.duplicate_item(Path::new("a.txt"), Path::new(""), "a2.txt", None, None);
    result.unwrap();
    assert_eq!(dup, Some(PathBuf::from("a2.txt")));
    assert_eq!(replace_count(&f.zip), 4);

    // Delete 2 items in a single rewrite.
    w.delete_items(
        &[PathBuf::from("a.txt"), PathBuf::from("/d")],
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(replace_count(&f.zip), 5);

    let after = read_all(&f.zip);
    let listed: Vec<&str> = after.iter().map(|(n, _)| n.as_str()).collect();
    assert!(listed.contains(&"renamed.txt") && listed.contains(&"a2.txt"));
    assert!(listed.contains(&"newdir/e.txt"));
    assert!(!listed.contains(&"a.txt") && !listed.iter().any(|n| n.starts_with("d/")));
    assert!(!listed.contains(&"old.txt"));
    // The contents of the duplicate stay the same as the source.
    assert!(after.contains(&("a2.txt".to_string(), b"a".to_vec())));
}

#[test]
fn delete_items_returns_no_trash_and_declares_permanent() {
    let f = fixture(&[("a.txt", Some(b"a")), ("b.txt", Some(b"b"))]);
    let w = writable(&f);
    assert!(w.supports_permanent_delete());
    assert!(!w.supports_native_transfer());
    let calls = std::sync::Mutex::new(Vec::new());
    let progress = |p: ProgressInfo| calls.lock().unwrap().push(p.processed_items);
    let trashed = w
        .delete_items(&[PathBuf::from("a.txt")], None, None, Some(&progress), None)
        .unwrap();
    assert!(trashed.is_empty(), "there is no material for Undo");
    assert_eq!(*calls.lock().unwrap(), vec![1]);
    w.delete_items_permanently(&[PathBuf::from("b.txt")], None, None, None, None)
        .unwrap();
    assert!(names(&f.zip).is_empty());
}

#[test]
fn exists_sees_staged_additions_during_a_batch() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    assert_eq!(
        w.create_dir(Path::new(""), "d", None).unwrap(),
        PathBuf::from("d")
    );
    write_through(w, "d/x.txt", b"xyz", true);
    write_through(w, "deep/er/y.txt", b"y", true);

    assert!(f.fs.exists(Path::new("d")));
    assert!(f.fs.exists(Path::new("/d/x.txt")));
    // The ancestor directories exist too (even if the archive has no explicit entry).
    assert!(f.fs.exists(Path::new("deep/er")));
    assert_eq!(
        f.fs.get_item(Path::new("d")).unwrap().file_type,
        FileType::Directory
    );
    let file = f.fs.get_item(Path::new("d/x.txt")).unwrap();
    assert_eq!((file.file_type, file.size), (FileType::File, 3));
    assert!(file.last_modified.is_some());
    assert!(!f.fs.exists(Path::new("nothing")));
    // Existing ones remain visible as they are.
    assert!(f.fs.exists(Path::new("a.txt")));
    // A duplicate creation is also refused by looking at the staged ones.
    assert!(matches!(
        w.create_dir(Path::new(""), "d", None),
        Err(AppError::AlreadyExists(_))
    ));

    // The archive does not change until commit.
    assert_eq!(replace_count(&f.zip), 0);
    assert_eq!(names(&f.zip), vec!["a.txt"]);
    let provider = ZipArchiveProvider::with_code_page(932);
    assert!(
        !provider
            .list_directory(&f.zip, Path::new(""), None)
            .unwrap()
            .iter()
            .any(|e| e.name == "d")
    );

    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1, "once for the whole batch");
    let listed = names(&f.zip);
    assert!(listed.contains(&"d/x.txt".to_string()));
    assert!(listed.contains(&"deep/er/y.txt".to_string()));
    // After commit, the archive answers, not the staged ones.
    assert!(f.fs.exists(Path::new("d/x.txt")));
}

#[test]
fn update_timestamps_in_a_batch_amends_the_staged_entry_or_retimes_an_existing_one() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let t1 = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let t2 = t1 + std::time::Duration::from_secs(86_400 * 2);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.update_timestamps(Path::new("n.txt"), None, Some(t1), None, None)
        .unwrap();
    w.update_timestamps(Path::new("a.txt"), None, Some(t2), None, None)
        .unwrap();
    w.update_timestamps(Path::new("a.txt"), None, None, None, None)
        .unwrap();
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);

    let provider = ZipArchiveProvider::with_code_page(932);
    let entries = provider.list_entries(&f.zip, None).unwrap();
    let within = |name: &str, want: std::time::SystemTime| {
        let got = entries
            .iter()
            .find(|e| e.name == name)
            .unwrap()
            .last_modified
            .unwrap();
        let diff = got
            .duration_since(want)
            .unwrap_or_else(|e| e.duration())
            .as_secs();
        // A DOS date-time has 2-second precision and is a local wall clock.
        assert!(diff <= 3, "{name}: {diff}s");
    };
    within("n.txt", t1);
    within("a.txt", t2);
    assert_eq!(
        w.read_timestamps(Path::new("a.txt")).unwrap().modified,
        entries
            .iter()
            .find(|e| e.name == "a.txt")
            .unwrap()
            .last_modified
    );
}

/// A ZIP entry holds a DOS date and time, local 1980 to 2107: a time outside is refused when it is
/// set, in or out of a batch, and the archive is not touched (#3457). Before the fix it was stored
/// as 1980-01-01 and reported success.
#[test]
fn update_timestamps_refuses_a_date_outside_the_dos_range() {
    use chrono::TimeZone;
    let local = |y, mo, d, h, mi, s| {
        std::time::SystemTime::from(
            chrono::Local
                .with_ymd_and_hms(y, mo, d, h, mi, s)
                .single()
                .unwrap(),
        )
    };
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&f.zip).unwrap();
    let w = writable(&f);
    for refused in [
        local(1979, 12, 31, 23, 59, 59),
        local(1960, 1, 1, 12, 0, 0),
        local(2108, 1, 1, 0, 0, 0),
    ] {
        // A date problem, not "Invalid path:" (the wording the dialog would put in front).
        let err = w
            .update_timestamps(Path::new("a.txt"), None, Some(refused), None, None)
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err:?}"
        );
    }
    w.begin_write_batch().unwrap();
    assert!(
        w.update_timestamps(
            Path::new("a.txt"),
            None,
            Some(local(1975, 1, 1, 0, 0, 0)),
            None,
            None
        )
        .is_err()
    );
    w.commit_write_batch().unwrap();
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);

    // A file a transfer is adding is not failed for its time: it is stored as before.
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.update_timestamps(
        Path::new("n.txt"),
        None,
        Some(local(1975, 1, 1, 0, 0, 0)),
        None,
        None,
    )
    .unwrap();
    w.commit_write_batch().unwrap();
    assert_eq!(
        w.read_timestamps(Path::new("n.txt")).unwrap().modified,
        Some(local(1980, 1, 1, 0, 0, 0))
    );

    // The first instant of the range is written.
    let first = local(1980, 1, 1, 0, 0, 0);
    w.update_timestamps(Path::new("a.txt"), None, Some(first), None, None)
        .unwrap();
    assert_eq!(
        w.read_timestamps(Path::new("a.txt")).unwrap().modified,
        Some(first)
    );
}

#[test]
fn a_failed_commit_discards_the_staged_writes() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let before = std::fs::read(&f.zip).unwrap();
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.create_dir(Path::new(""), "d", None).unwrap();

    // Hold the archive open with no sharing, to make the rewrite fail.
    let hold = File::options()
        .read(true)
        .share_mode(0)
        .open(&f.zip)
        .unwrap();
    assert!(w.commit_write_batch().is_err());
    drop(hold);
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
    assert_eq!(replace_count(&f.zip), 0);

    // The staged files are discarded and the batch is closed: the next commit settles nothing.
    assert!(!f.fs.exists(Path::new("n.txt")));
    w.commit_write_batch().unwrap();
    assert_eq!(std::fs::read(&f.zip).unwrap(), before);
    // The next batch does not carry over the additions of the previous batch.
    w.begin_write_batch().unwrap();
    write_through(w, "m.txt", b"m", true);
    w.commit_write_batch().unwrap();
    assert_eq!(names(&f.zip), vec!["a.txt", "m.txt"]);
}

#[test]
fn nested_batches_commit_once_at_the_outermost() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    w.begin_write_batch().unwrap();
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 0, "an inner commit does not settle");
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    // An unpaired commit does nothing.
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
}

#[test]
fn root_targets_and_unsupported_operations_are_refused() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    assert!(matches!(
        w.delete_items(&[PathBuf::from("/")], None, None, None, None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(matches!(
        w.open_write(Path::new(""), None, None, None),
        Err(AppError::InvalidPath(_))
    ));
    assert!(matches!(
        w.set_attributes(Path::new("a.txt"), 0),
        Err(AppError::Unsupported)
    ));
    assert_eq!(w.timestamp_change_support(), TimestampSupport::ModifiedOnly);
    assert_eq!(
        f.fs.name_equivalence(),
        crate::domain::file_system::NameEquivalence::Exact
    );
}

#[test]
fn open_write_refuses_a_path_whose_kind_conflicts() {
    let f = fixture(&[("d/x", Some(b"x")), ("f", Some(b"f"))]);
    let w = writable(&f);
    let before = std::fs::read(&f.zip).unwrap();
    let refused = |r: Result<Box<dyn Write + Send>, AppError>| {
        let err = r.err().expect("should be refused");
        assert!(matches!(err, AppError::AlreadyExists(_)), "{err:?}");
    };

    // Outside a batch: a file on top of an existing folder, writing under an existing file.
    refused(w.open_write(Path::new("d"), None, None, None));
    refused(w.open_write(Path::new("f/y"), None, None, None));
    refused(w.open_write(Path::new("d/x/z"), None, None, None));
    assert!(matches!(
        w.create_dir_impl(Path::new("f"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));
    assert!(matches!(
        w.create_file(Path::new("d/x"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));

    // During a batch: under a staged file / on top of a staged folder is the same.
    w.begin_write_batch().unwrap();
    write_through(w, "n", b"n", true);
    write_through(w, "m/k", b"k", true);
    refused(w.open_write(Path::new("n/y"), None, None, None));
    refused(w.open_write(Path::new("m"), None, None, None));
    assert!(matches!(
        w.create_dir_impl(Path::new("n"), "q", None),
        Err(AppError::AlreadyExists(_))
    ));
    // Even when refused, the other items of the batch stay alive.
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(f.fs.exists(Path::new("n")));
    assert!(f.fs.exists(Path::new("m/k")));
    assert_ne!(std::fs::read(&f.zip).unwrap(), before);
}

#[test]
fn update_timestamps_on_a_missing_path_fails_now_not_at_commit() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    w.begin_write_batch().unwrap();
    write_through(w, "n.txt", b"n", true);
    let err = w
        .update_timestamps(Path::new("nope.txt"), None, Some(t), None, None)
        .unwrap_err();
    assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    // The failure is returned on the spot, and the whole batch does not fail.
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 1);
    assert!(f.fs.exists(Path::new("n.txt")));
}

#[test]
fn a_write_from_another_thread_during_a_batch_is_applied_immediately() {
    let f = fixture(&[("a.txt", Some(b"a"))]);
    let w = writable(&f);
    let provider = ZipArchiveProvider::with_code_page(932);
    let listed = |name: &str| {
        provider
            .list_entries(&f.zip, None)
            .unwrap()
            .iter()
            .any(|e| e.name == name)
    };

    // Thread A opens a batch and queues one item.
    w.begin_write_batch().unwrap();
    write_through(w, "from_a.txt", b"a", true);
    assert_eq!(replace_count(&f.zip), 0);

    // Thread B's write is not taken into A's batch; on flush it goes into the archive on the
    // spot.
    std::thread::scope(|scope| {
        scope
            .spawn(|| write_through(w, "from_b.txt", b"b", true))
            .join()
            .unwrap();
    });
    assert_eq!(replace_count(&f.zip), 1);
    assert!(listed("from_b.txt"), "visible before A's commit");
    assert!(!listed("from_a.txt"), "A's part is not settled yet");

    // A's commit adds only A's part.
    w.commit_write_batch().unwrap();
    assert_eq!(replace_count(&f.zip), 2);
    assert!(listed("from_a.txt"));
    assert!(listed("from_b.txt"));
}
