//! The scan job of duplicate file search (#879).
//!
//! The grouping itself is covered by the unit tests of `application::duplicate_finder`, so this
//! file looks at the **behavior as a job** — recursive enumeration, the staged comparison actually
//! cutting down the amount read, not silently dropping what could not be read, cancellation, and
//! progress.
//!
//! "The comparison is staged" cannot be told from the result (comparing everything with everything
//! gives the same answer). The **FS call log** (`OpenRead` / `OpenReadBounded`) is used to confirm
//! even that nothing was read.

use super::super::*;
use crate::application::duplicate_finder::{
    DuplicateCandidate, DuplicateHashCache, DuplicateScan, PARTIAL_HASH_BYTES,
};
use crate::domain::file_system::{ByteProgressScope, FileItem, FileType, ProgressInfo};
use crate::tests::mocks::{CallLog, MockFileSystem};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

const ROOT: &str = r"C:\work";

/// The attribute bit of a reparse point (symbolic link / junction).
const REPARSE: u32 = 0x0000_0400;

fn path(rel: &str) -> PathBuf {
    PathBuf::from(format!(r"{ROOT}\{rel}"))
}

fn file_item(rel: &str, size: u64, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::File, size, None, attributes)
}

fn dir_item(rel: &str, attributes: u32) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    FileItem::new(name, p, FileType::Directory, 0, None, attributes)
}

/// Places a file with content `data` at `rel` and returns its `FileItem` (the size equals the
/// real one).
fn place(fs: &MockFileSystem, rel: &str, data: &[u8]) -> FileItem {
    fs.set_read_data(path(rel), data.to_vec());
    file_item(rel, data.len() as u64, 0)
}

/// Reduces a scan result to a "name → location" mapping.
fn locations(scan: &DuplicateScan) -> Vec<(String, String)> {
    scan.groups
        .iter()
        .flat_map(|g| g.files.iter())
        .map(|f| (f.name.clone(), f.location.clone()))
        .collect()
}

fn scan_job(fs: &Arc<MockFileSystem>, collected: &Arc<Mutex<DuplicateScan>>) -> DuplicateScanJob {
    DuplicateScanJob {
        roots: vec![DuplicateScanRoot {
            path: PathBuf::from(ROOT),
            label: "work".into(),
            fs: fs.clone(),
        }],
        references: vec![],
        filter: None,
        hash_cache: Arc::new(DuplicateHashCache::new()),
        collected: collected.clone(),
    }
}

/// Runs the job on its own (without going through a worker thread). Also returns the progress
/// collected.
fn run(job: &dyn FileJob, token: &AtomicBool) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    run_with(job, token, |_| {})
}

/// Runs while watching the progress (for raising the cancellation midway).
fn run_with(
    job: &dyn FileJob,
    token: &AtomicBool,
    watch: impl Fn(&ProgressInfo) + Send + Sync,
) -> (Result<(), AppError>, Vec<ProgressInfo>) {
    let seen: Mutex<Vec<ProgressInfo>> = Mutex::new(Vec::new());
    let result = {
        let record = |info: ProgressInfo| {
            watch(&info);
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

/// Reduces a scan result to "the names per group" (compared with the order preserved).
fn group_names(scan: &DuplicateScan) -> Vec<Vec<String>> {
    scan.groups
        .iter()
        .map(|g| g.files.iter().map(|f| f.name.clone()).collect())
        .collect()
}

fn opened_whole(fs: &MockFileSystem, rel: &str) -> bool {
    fs.get_calls().contains(&CallLog::OpenRead(path(rel)))
}

fn opened_head(fs: &MockFileSystem, rel: &str) -> bool {
    fs.get_calls()
        .contains(&CallLog::OpenReadBounded(path(rel), PARTIAL_HASH_BYTES))
}

/// Files with identical content form a group, and those that do not match do not appear
/// (acceptance criterion 1).
#[test]
fn identical_files_are_grouped_and_others_are_not() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"same content"),
        place(&fs, "b.txt", b"same content"),
        // A different length = it does not even enter the size group.
        place(&fs, "c.txt", b"different"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = scan_job(&fs, &collected);
    assert_eq!(job.op_type(), file_op::FIND_DUPLICATES);
    assert_eq!(job.lane(), JobLane::Concurrent);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let scan = collected.lock().unwrap().clone();
    assert_eq!(group_names(&scan), vec![vec!["a.txt", "b.txt"]]);
    assert_eq!(scan.groups[0].size, "same content".len() as u64);
}

/// The cancel token is handed to the entry point of the head hash (bounded read) (#2108).
///
/// The reader of an archive (waiting for a NAS to resume, a tar entry boundary) can be stopped
/// only once the token reaches it. A mutation where `hash_file` calls `open_read_bounded` with
/// `None` is detected here.
#[test]
fn head_hash_hands_the_cancel_token_to_the_bounded_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"same content"),
        place(&fs, "b.txt", b"same content"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = scan_job(&fs, &collected);
    assert!(run(&job, &AtomicBool::new(false)).0.is_ok());

    let supplied = fs.open_read_bounded_cancel_supplied.lock().unwrap();
    assert!(
        !supplied.is_empty(),
        "the head hash should use a bounded read"
    );
    assert!(
        supplied.iter().all(|&v| v),
        "the cancel token should be passed to every bounded read call: {supplied:?}"
    );
}

/// **Files of the same size but different content are not duplicates** (acceptance criterion 2).
///
/// The difference is placed **after** the head block. If the judgment looked only at the head,
/// this would fail here (the first 64 KiB of the two are completely identical).
#[test]
fn same_size_with_different_content_is_not_a_duplicate() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let head = vec![b'x'; PARTIAL_HASH_BYTES as usize];
    let mut a = head.clone();
    a.extend_from_slice(b"tail-A");
    let mut b = head;
    b.extend_from_slice(b"tail-B");
    assert_eq!(
        a.len(),
        b.len(),
        "the sizes must be the same or this verifies nothing"
    );

    let items = vec![place(&fs, "a.bin", &a), place(&fs, "b.bin", &b)];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert!(
        scan.groups.is_empty(),
        "files that differ only at the end must not be reported as duplicates: {:?}",
        group_names(&scan)
    );
    // The heads matched, so it went on to the stage that reads the whole file (= the 3rd stage is
    // actually working).
    assert!(
        opened_whole(&fs, "a.bin") && opened_whole(&fs, "b.bin"),
        "a pair whose heads match should be judged by reading the whole file: {:?}",
        fs.get_calls()
    );
}

/// If they already differ at the head block, **the whole file is not read** (the 2nd stage is
/// cutting down the candidates).
#[test]
fn files_differing_in_the_head_are_never_read_in_full() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let size = PARTIAL_HASH_BYTES as usize + 100;
    let a = vec![b'a'; size];
    let b = vec![b'b'; size];
    let items = vec![place(&fs, "a.bin", &a), place(&fs, "b.bin", &b)];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    assert!(collected.lock().unwrap().groups.is_empty());
    assert!(
        opened_head(&fs, "a.bin"),
        "the head should be read with an upper limit: {:?}",
        fs.get_calls()
    );
    assert!(
        !opened_whole(&fs, "a.bin") && !opened_whole(&fs, "b.bin"),
        "a pair that differs at the head must not be read in full: {:?}",
        fs.get_calls()
    );
}

/// **A file with a unique size is not read at all, not even one byte** (the part where the 1st
/// stage works best).
#[test]
fn files_with_a_unique_size_are_never_opened() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![
        place(&fs, "a.txt", b"aa"),
        place(&fs, "b.txt", b"bb"),
        place(&fs, "lonely.txt", b"unique length here"),
    ];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    assert!(
        !opened_head(&fs, "lonely.txt") && !opened_whole(&fs, "lonely.txt"),
        "a file with a unique size must not be opened: {:?}",
        fs.get_calls()
    );
}

/// Zero-byte files are also grouped as matching content (not silently dropped).
#[test]
fn zero_byte_files_are_reported_as_duplicates() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let items = vec![place(&fs, "x", b""), place(&fs, "y", b"")];
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );
    assert_eq!(
        group_names(&collected.lock().unwrap()),
        vec![vec!["x", "y"]]
    );
}

/// Searches across subfolders (duplicates are not necessarily in the same folder).
#[test]
fn duplicates_are_found_across_subdirectories() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "top.txt", b"payload"), dir_item("sub", 0)],
    );
    fs.set_directory_listing(
        path("sub"),
        vec![
            place(&fs, r"sub\deep.txt", b"payload"),
            dir_item(r"sub\inner", 0),
        ],
    );
    fs.set_directory_listing(
        path(r"sub\inner"),
        vec![place(&fs, r"sub\inner\deepest.txt", b"payload")],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );
    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["top.txt", "deep.txt", "deepest.txt"]],
        "they should form one group regardless of depth"
    );
    // The location is the path relative to the origin, built **while the scan descends**. Deriving
    // it from `path.parent()` would make every row the same string on an ID-based cloud FS
    // (`gdrive://{id}`), so files with the same name could not be told apart (the same trap as
    // #1164: a judgment that leans on the shape of the path).
    assert_eq!(
        locations(&scan),
        vec![
            ("top.txt".to_string(), String::new()),
            ("deep.txt".to_string(), "sub".to_string()),
            ("deepest.txt".to_string(), "sub/inner".to_string()),
        ],
        "directly under the origin should be empty, and below it a relative path"
    );
}

/// A reparse point is followed neither as a file nor as a folder, and is counted (the same rule
/// as #940).
///
/// Following a folder would never terminate because of a junction cycle, and a file is not an
/// independent copy, so it must not be offered as a deletion candidate. This also checks that
/// **nothing is silently dropped**.
#[test]
fn reparse_points_are_skipped_and_counted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let link = {
        fs.set_read_data(path("link.txt"), b"payload".to_vec());
        file_item("link.txt", 7, REPARSE)
    };
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            link,
            dir_item("junction", REPARSE),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "links must not be put into a group"
    );
    assert_eq!(
        scan.skipped_links, 2,
        "both the file and the folder are counted"
    );
    assert!(
        !fs.get_calls()
            .contains(&CallLog::ListDirectory(path("junction"))),
        "must not enter the junction: {:?}",
        fs.get_calls()
    );
}

/// A deduplicated file (a reparse point whose content can still be read transparently) becomes a
/// candidate and is grouped with a normal file of the same content. A tag that cannot be read
/// (AppExecLink) is counted and skipped as before (#2402).
///
/// It also does not descend into an opaque folder that is not a name surrogate (a DFS link).
/// AppExecLink is of type `Symlink`, so the file type also stops it, but a DFS link is of type
/// `Directory`, so only the reparse judgment stops it.
///
/// Fails when: the judgment of the duplicate search `walk` is reverted to `is_reparse_point()`
/// (the deduplicated file no longer enters a group), or loosened to `is_link_reparse_point()` (a
/// file of the same content inside the DFS link enters a group).
#[test]
fn a_dedup_file_is_a_candidate_but_an_app_exec_link_is_skipped() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(path("dedup.bin"), b"payload".to_vec());
    fs.set_read_data(path("exec.exe"), b"payload".to_vec());
    let dedup = file_item("dedup.bin", 7, REPARSE | 0x20).with_reparse_tag(0x8000_0013);
    let app_exec = {
        let p = path("exec.exe");
        FileItem::new(
            "exec.exe".to_string(),
            p,
            FileType::Symlink,
            7,
            None,
            REPARSE | 0x20,
        )
        .with_reparse_tag(0x8000_001B)
    };
    let dfs_link = dir_item("dfs", REPARSE | 0x10).with_reparse_tag(0x8000_000A);
    fs.set_directory_listing(path("dfs"), vec![place(&fs, r"dfs\b.txt", b"payload")]);
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.txt", b"payload"), dedup, app_exec, dfs_link],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "dedup.bin"]],
        "a deduplicated file enters a group as a real file"
    );
    assert_eq!(
        scan.skipped_links, 2,
        "AppExecLink and the DFS link are counted"
    );
}

/// **Links on an FS that has no attribute bits are excluded too.**
///
/// SFTP / FTP return a link as `FileType::Symlink` + `attributes = 0` (only the local FS sets the
/// attribute bits). If only the attributes were looked at, these links would become candidates as
/// normal files, and since `open_read` follows the target on the server side, they would **line
/// up in the same group as the real file**. If the user then keeps the link and deletes the real
/// file, the link breaks.
#[test]
fn symlinks_without_the_reparse_attribute_are_skipped_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // A link from which the same content as the target can be read (as followed on the server
    // side). The attributes are 0.
    fs.set_read_data(path("link.txt"), b"payload".to_vec());
    let link = FileItem::new(
        "link.txt".to_string(),
        path("link.txt"),
        FileType::Symlink,
        7,
        None,
        0,
    );
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            link,
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    assert!(
        run(&scan_job(&fs, &collected), &AtomicBool::new(false))
            .0
            .is_ok()
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "a link must not line up in the same group as the real file"
    );
    assert_eq!(scan.skipped_links, 1);
    assert!(
        !opened_head(&fs, "link.txt") && !opened_whole(&fs, "link.txt"),
        "must not go and read the link: {:?}",
        fs.get_calls()
    );
}

/// **Do not fold "only the head cannot be read" into "cannot be read".**
///
/// A format that cannot be read sequentially (RAR) cannot extract the head of an entry that
/// exceeds the limit, and the contract is to return [`AppError::ArchiveEntryTooLarge`] (#1094).
/// If that were folded into a read failure, the entry would always vanish from the candidates even
/// when its content is the same, and would even be counted as "could not be read" — although it
/// can in fact be read. The judgment should continue by reading the whole file.
#[test]
fn entries_that_cannot_be_read_bounded_fall_back_to_a_whole_read() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // Three files whose heads match. The **first one** is made the "only the head cannot be read"
    // kind — giving up midway through a group would let the candidates after it slip past the
    // bookkeeping, so it is put first to push the route through as far as possible.
    let size = PARTIAL_HASH_BYTES as usize + 200;
    let data = vec![b'r'; size];
    let items = vec![
        place(&fs, "a.bin", &data),
        place(&fs, "b.bin", &data),
        place(&fs, "c.bin", &data),
    ];
    fs.set_bounded_read_too_large(path("a.bin"));
    fs.set_directory_listing(PathBuf::from(ROOT), items);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.bin", "b.bin", "c.bin"]],
        "the one whose head alone cannot be read must not be dropped from the candidates"
    );
    assert_eq!(
        scan.unreadable_files, 0,
        "what could be read must not be counted as \"could not be read\""
    );
    assert!(
        opened_whole(&fs, "a.bin"),
        "when the bounded read fails, the whole file should be read: {:?}",
        fs.get_calls()
    );

    // **Look at the progress midway too.** If only the completion result were looked at, the
    // `sync_to` at the end of the group would make the books balance, so a progress that "stays at
    // 0 throughout and jumps all at once at the end" would pass green.
    let byte_progress: Vec<&ProgressInfo> = seen
        .iter()
        .filter(|i| i.byte_scope == ByteProgressScope::Job)
        .collect();
    assert!(
        byte_progress
            .iter()
            .any(|i| i.processed_items > 0 && i.processed_items < 3),
        "the count did not advance during the whole-file hash: {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_items)
            .collect::<Vec<_>>()
    );
    // Also check **that the total has been reached at the moment the last file finishes being
    // read**. The `sync_to` at the end of the group makes the books balance, so whether it "jumped
    // there at the end" or "built up while reading" cannot be told from the final value alone.
    // Having two reports that reach the total (at the moment reading finishes + at the group
    // boundary) shows that the bookkeeping is not missing for any candidate — if even one file
    // failed to add up its head portion, the value at the moment reading finishes would not reach
    // the total and there would be only one such report.
    let total = (size * 3) as u64;
    let reached = byte_progress
        .iter()
        .filter(|i| i.processed_bytes == total)
        .count();
    assert!(
        reached >= 2,
        "the total was not reached when reading finished (the head portion is missing per candidate): {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_bytes)
            .collect::<Vec<_>>()
    );
    let last = byte_progress.last().expect("there should be byte progress");
    assert_eq!(last.processed_bytes, total);
    assert_eq!(last.processed_items, 3);
}

/// A folder that could not be read is skipped and the scan continues, but the count is kept.
///
/// Swallowing it would report the duplicates in that branch as "none".
#[test]
fn unreadable_subdirectory_is_skipped_but_counted() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            // No listing is set = the enumeration fails.
            dir_item("locked", 0),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(
        result.is_ok(),
        "a single unreadable branch below must not make the job fail"
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(group_names(&scan), vec![vec!["a.txt", "b.txt"]]);
    assert_eq!(scan.unreadable_dirs, 1);
    assert!(
        !scan.is_conclusively_empty(),
        "as long as there is a branch that could not be read, \"no duplicates\" cannot be claimed"
    );
}

/// **When the origin itself cannot be read, the job fails.** If that cannot be told apart from 0
/// results, "no duplicates" would be displayed even though nothing could be searched.
#[test]
fn unreadable_root_fails_the_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(
        result.is_err(),
        "if the origin cannot be read, it should be returned as a failure"
    );
}

/// A file that could not be read is removed from the candidates, but the count is kept. **It has
/// not been confirmed that it is not a duplicate.**
#[test]
fn unreadable_file_is_counted_and_does_not_abort_the_scan() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // `ghost.txt` is put only in the listing and gets no read_data (= it cannot be opened).
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
            file_item("ghost.txt", 7, 0),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(
        result.is_ok(),
        "a single unreadable file must not throw away the whole scan"
    );

    let scan = collected.lock().unwrap().clone();
    assert_eq!(
        group_names(&scan),
        vec![vec!["a.txt", "b.txt"]],
        "the judgment for what could be read should continue"
    );
    assert_eq!(scan.unreadable_files, 1);
    assert!(!scan.is_conclusively_empty());
}

/// The scan can be canceled midway (acceptance criterion 3). **A partial result is not
/// written** — it would let the user delete files while a counterpart in a place not yet examined
/// is overlooked.
#[test]
fn cancellation_during_the_scan_aborts_without_writing_results() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, _) = run(&scan_job(&fs, &collected), &AtomicBool::new(true));

    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert_eq!(
        *collected.lock().unwrap(),
        DuplicateScan::default(),
        "a partial result must not be written on cancellation"
    );
}

/// Stopping in the middle of the hash computation is also returned as an abort.
///
/// The check at the top of the enumeration loop alone cannot stop it while a single large file is
/// being read (the same route as the hole #643 stepped into in a mutation test).
#[test]
fn cancellation_during_hashing_aborts_the_job() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let big = vec![b'x'; 300_000];
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.bin", &big), place(&fs, "b.bin", &big)],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let token = AtomicBool::new(false);
    // Stop once the enumeration has finished and the byte denominator is out (= the hash stage was
    // entered).
    let (result, _) = run_with(&scan_job(&fs, &collected), &token, |info| {
        if info.byte_scope == ByteProgressScope::Job && info.processed_bytes > 0 {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });

    assert!(
        matches!(result, Err(AppError::OperationCancelled)),
        "cancellation during the hash computation should also be returned as an abort: {result:?}"
    );
    assert_eq!(*collected.lock().unwrap(), DuplicateScan::default());
}

/// While enumerating, it is "calculating the total" (#1234). If it claimed to be `Job` without a
/// denominator, the speed estimation would read the progress during the scan as one sample's
/// worth of transferred amount and the initial speed would spike.
#[test]
fn progress_reports_calculating_while_enumerating() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.txt", b"payload"),
            place(&fs, "b.txt", b"payload"),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (_, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));

    assert_eq!(
        seen.first().map(|i| i.byte_scope),
        Some(ByteProgressScope::Calculating),
        "there is no denominator while enumerating: {seen:?}"
    );
    assert!(
        seen.iter().any(|i| i.byte_scope == ByteProgressScope::Job),
        "the denominator becomes known at the hash stage: {seen:?}"
    );
}

/// **The progress reaches the total.** If the files that dropped out at the 2nd stage (= the
/// portion that was not read in full) were not booked, the bar would complete while stopped
/// midway.
#[test]
fn progress_reaches_the_total_even_when_candidates_drop_out_early() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let size = PARTIAL_HASH_BYTES as usize + 500;
    // Four files of the same size. Two drop out at the head, and two are read in full and match.
    let dup = vec![b'd'; size];
    let mut odd_a = vec![b'a'; size];
    odd_a[0] = b'1';
    let mut odd_b = vec![b'b'; size];
    odd_b[0] = b'2';
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "dup1.bin", &dup),
            place(&fs, "odd1.bin", &odd_a),
            place(&fs, "dup2.bin", &dup),
            place(&fs, "odd2.bin", &odd_b),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());
    assert_eq!(
        group_names(&collected.lock().unwrap()),
        vec![vec!["dup1.bin", "dup2.bin"]]
    );

    let byte_progress: Vec<&ProgressInfo> = seen
        .iter()
        .filter(|i| i.byte_scope == ByteProgressScope::Job)
        .collect();
    let last = byte_progress.last().expect("there should be byte progress");
    assert_eq!(
        last.total_bytes,
        (size * 4) as u64,
        "the total size of the 4 candidates"
    );
    assert_eq!(
        last.processed_bytes, last.total_bytes,
        "unless the dropped candidates' portion is booked, the bar does not reach the end"
    );
    assert_eq!(last.processed_items, 4);
    // **The count advances without waiting for the group boundary.** In a scan with only one size
    // group (which is exactly this case), counting only at the boundary would leave the count bar
    // of the progress dialog stuck at 0 until the very end.
    assert!(
        seen.iter()
            .any(|i| i.processed_items > 0 && i.processed_items < 4),
        "the count did not advance during the 2nd stage: {:?}",
        seen.iter().map(|i| i.processed_items).collect::<Vec<_>>()
    );
    assert!(
        byte_progress
            .windows(2)
            .all(|w| w[0].processed_items <= w[1].processed_items),
        "the count must not go backward: {:?}",
        byte_progress
            .iter()
            .map(|i| i.processed_items)
            .collect::<Vec<_>>()
    );
    assert!(
        byte_progress
            .windows(2)
            .all(|w| w[0].processed_bytes <= w[1].processed_bytes),
        "the ratio must not go backward: {byte_progress:?}"
    );
    assert!(
        byte_progress
            .iter()
            .all(|i| i.processed_bytes <= i.total_bytes),
        "the ratio must not exceed 100%: {byte_progress:?}"
    );
}

/// The ratio does not break even when the listed size is smaller than the real one (the
/// numerator is capped at the total).
#[test]
fn progress_stays_within_bounds_when_the_listed_size_is_stale() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    // The listing says 10 bytes but the real size is 100 bytes. Both claim the same size, so the
    // 1st stage passes, and the amount actually read exceeds the total.
    for name in ["a.bin", "b.bin"] {
        fs.set_read_data(path(name), vec![b'x'; 100]);
    }
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![file_item("a.bin", 10, 0), file_item("b.bin", 10, 0)],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let (result, seen) = run(&scan_job(&fs, &collected), &AtomicBool::new(false));
    assert!(result.is_ok());
    assert!(
        seen.iter().all(|i| i.processed_bytes <= i.total_bytes),
        "the progress exceeds the total: {seen:?}"
    );
}

/// The completion route is `GenericNoRefresh`. **It uses the progress dialog and cancellation but
/// does not re-enumerate** — the scan changes nothing, so re-enumerating would yield no new
/// information, would only make the selection state of both panes waver, and on a cloud FS would
/// only hit the listing API needlessly (the same judgment as #643).
#[test]
fn completion_route_uses_the_progress_dialog_without_relisting() {
    assert_eq!(
        file_op::completion_route(file_op::FIND_DUPLICATES),
        file_op::CompletionRoute::GenericNoRefresh
    );
}

// ---- Multiple origins, reference files and filtering for all duplicates (#1466) ----

fn root_of(path: &str, label: &str, fs: &Arc<MockFileSystem>) -> DuplicateScanRoot {
    DuplicateScanRoot {
        path: PathBuf::from(path),
        label: label.into(),
        fs: fs.clone(),
    }
}

fn job_with(
    roots: Vec<DuplicateScanRoot>,
    references: Vec<DuplicateReference>,
    filter: Option<crate::application::item_condition::ItemCondition>,
    collected: &Arc<Mutex<DuplicateScan>>,
) -> DuplicateScanJob {
    DuplicateScanJob {
        roots,
        references,
        filter,
        hash_cache: Arc::new(DuplicateHashCache::new()),
        collected: collected.clone(),
    }
}

/// One reference (the full path `full` on `fs`, with content `data`).
fn reference_on(fs: &Arc<MockFileSystem>, full: &str, data: &[u8]) -> DuplicateReference {
    let p = PathBuf::from(full);
    fs.set_read_data(p.clone(), data.to_vec());
    DuplicateReference {
        candidate: DuplicateCandidate {
            name: p.file_name().unwrap().to_string_lossy().into_owned(),
            path: p,
            size: data.len() as u64,
            modified: None,
            location: "ref".into(),
            source: 0,
            is_reference: false,
        },
        fs: fs.clone(),
    }
}

fn scan_of(job: &DuplicateScanJob, collected: &Arc<Mutex<DuplicateScan>>) -> DuplicateScan {
    let (result, _) = run(job, &AtomicBool::new(false));
    assert!(result.is_ok(), "{result:?}");
    collected.lock().unwrap().clone()
}

/// A group spanning two origins appears, and the location is `label/relative-path` (directly
/// under an origin it is `label`).
#[test]
fn multiple_roots_find_cross_root_duplicates() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let one = PathBuf::from(r"C:\a\sub\one.txt");
    fs.set_read_data(one.clone(), b"payload".to_vec());
    fs.set_directory_listing(
        PathBuf::from(r"C:\a"),
        vec![FileItem::new(
            "sub".into(),
            PathBuf::from(r"C:\a\sub"),
            FileType::Directory,
            0,
            None,
            0,
        )],
    );
    fs.set_directory_listing(
        PathBuf::from(r"C:\a\sub"),
        vec![FileItem::new(
            "one.txt".into(),
            one,
            FileType::File,
            7,
            None,
            0,
        )],
    );
    let two = PathBuf::from(r"C:\b\two.txt");
    fs.set_read_data(two.clone(), b"payload".to_vec());
    fs.set_directory_listing(
        PathBuf::from(r"C:\b"),
        vec![FileItem::new(
            "two.txt".into(),
            two,
            FileType::File,
            7,
            None,
            0,
        )],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(r"C:\a", "A", &fs), root_of(r"C:\b", "B", &fs)],
        vec![],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(
        locations(&scan),
        vec![
            ("one.txt".to_string(), "A/sub".to_string()),
            ("two.txt".to_string(), "B".to_string()),
        ]
    );
}

/// Even when both origin X and X/sub are passed, a file in X/sub is not grouped with itself.
#[test]
fn nested_roots_do_not_pair_a_file_with_itself() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let inner = place(&fs, r"sub\only.txt", b"unique content");
    fs.set_directory_listing(PathBuf::from(ROOT), vec![dir_item("sub", 0)]);
    fs.set_directory_listing(path("sub"), vec![inner]);

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![
            root_of(ROOT, "work", &fs),
            root_of(&format!(r"{ROOT}\sub"), "sub", &fs),
        ],
        vec![],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert!(
        scan.groups.is_empty(),
        "the same file must not be found twice and grouped with itself: {:?}",
        group_names(&scan)
    );
}

/// The filter applies only to files; folders are descended into without being filtered.
#[test]
fn filter_excludes_non_matching_files_but_descends_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.bin", b"same"),
            place(&fs, "b.bin", b"same"),
            dir_item("deep", 0),
        ],
    );
    fs.set_directory_listing(
        path("deep"),
        vec![
            place(&fs, r"deep\c.txt", b"text!"),
            place(&fs, r"deep\d.txt", b"text!"),
        ],
    );

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let filter = crate::application::item_condition::ItemCondition::parse("*.txt").condition;
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![],
        Some(filter),
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["c.txt", "d.txt"]]);
    assert!(
        !opened_head(&fs, "a.bin") && !opened_whole(&fs, "a.bin"),
        "files excluded by the filter must not be read: {:?}",
        fs.get_calls()
    );
}

/// Reference mode reports only the groups that contain a reference (duplicates unrelated to a
/// reference are not shown).
#[test]
fn reference_mode_reports_only_groups_with_reference() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let reference_fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "copy.txt", b"wanted"),
            place(&fs, "x.txt", b"other!"),
            place(&fs, "y.txt", b"other!"),
        ],
    );
    let reference = reference_on(&reference_fs, r"R:\ref\orig.txt", b"wanted");

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["orig.txt", "copy.txt"]]);
    assert!(scan.groups[0].files[0].is_reference);
    assert!(!scan.groups[0].files[1].is_reference);
}

/// Even when a reference is under the search target, the reference is not grouped with itself.
#[test]
fn reference_mode_never_pairs_reference_with_itself() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let item = place(&fs, "ref.txt", b"content");
    fs.set_directory_listing(PathBuf::from(ROOT), vec![item]);
    let reference = reference_on(&fs, &format!(r"{ROOT}\ref.txt"), b"content");

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert!(
        scan.groups.is_empty(),
        "a candidate with the same path as the reference must not be grouped: {:?}",
        group_names(&scan)
    );
}

/// A reference on another FS is read through that FS and a group appears (it cannot be opened on
/// the search target's FS).
#[test]
fn reference_on_other_fs_is_read_through_its_own_fs() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let reference_fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(PathBuf::from(ROOT), vec![place(&fs, "copy.txt", b"wanted")]);
    let reference = reference_on(&reference_fs, r"R:\ref\orig.txt", b"wanted");

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["orig.txt", "copy.txt"]]);
    assert_eq!(scan.unreadable_files, 0);
    let ref_path = PathBuf::from(r"R:\ref\orig.txt");
    let touches_ref = |c: &CallLog| match c {
        CallLog::OpenReadBounded(p, _) | CallLog::OpenRead(p) => *p == ref_path,
        _ => false,
    };
    assert!(
        reference_fs.get_calls().iter().any(touches_ref),
        "the reference should be read on its own FS: {:?}",
        reference_fs.get_calls()
    );
    assert!(
        !fs.get_calls().iter().any(touches_ref),
        "the reference must not be opened on the search target's FS"
    );
}

/// Duplicates of the same size that are unrelated to a reference are not read at all, not even
/// one byte.
#[test]
fn reference_mode_skips_size_groups_without_reference() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "x.txt", b"other!"),
            place(&fs, "y.txt", b"other!"),
            place(&fs, "copy.txt", b"wanted!!"),
        ],
    );
    let reference = reference_on(&fs, r"R:\ref\orig.txt", b"wanted!!");

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["orig.txt", "copy.txt"]]);
    for rel in ["x.txt", "y.txt"] {
        assert!(
            !opened_head(&fs, rel) && !opened_whole(&fs, rel),
            "a size group unrelated to the reference must not be read ({rel}): {:?}",
            fs.get_calls()
        );
    }
}

// ---- Partial and total failure of origins (#1466) ----

/// Even if one origin cannot be enumerated, the groups from the side that could be read appear.
/// The failure is counted in `unreadable_dirs` (the result is incomplete, so "no duplicates"
/// cannot be claimed). The job does not become an Err.
#[test]
fn partial_root_failure_keeps_results_and_counts_unreadable() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(r"C:\a"),
        vec![
            FileItem::new(
                "one.txt".into(),
                PathBuf::from(r"C:\a\one.txt"),
                FileType::File,
                7,
                None,
                0,
            ),
            FileItem::new(
                "two.txt".into(),
                PathBuf::from(r"C:\a\two.txt"),
                FileType::File,
                7,
                None,
                0,
            ),
        ],
    );
    fs.set_read_data(PathBuf::from(r"C:\a\one.txt"), b"payload".to_vec());
    fs.set_read_data(PathBuf::from(r"C:\a\two.txt"), b"payload".to_vec());
    // No listing is set for `C:\b` = the enumeration of the origin fails.

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(r"C:\a", "A", &fs), root_of(r"C:\b", "B", &fs)],
        vec![],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["one.txt", "two.txt"]]);
    assert_eq!(scan.unreadable_dirs, 1);
    assert!(!scan.is_conclusively_empty());
}

/// If no origin can be enumerated, the job fails. No result is written (it stays at the default).
#[test]
fn all_roots_failing_is_an_error() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(r"C:\a", "A", &fs), root_of(r"C:\b", "B", &fs)],
        vec![],
        None,
        &collected,
    );
    let (result, _) = run(&job, &AtomicBool::new(false));
    assert!(
        result.is_err(),
        "if no origin can be read, it fails: {result:?}"
    );
    assert_eq!(*collected.lock().unwrap(), DuplicateScan::default());
}

// ---- Folding aliases by the ID of the real file (#1466) ----

fn identity(file_id: u128) -> crate::domain::file_system::FileIdentity {
    crate::domain::file_system::FileIdentity {
        volume_serial: 7,
        file_id,
    }
}

/// Two files whose real-file ID is the same even though their paths differ (via a junction, a
/// drive assignment vs. UNC, a hard link) are not grouped. They are grouped with a different real
/// file, `c.bin`.
/// Fails when: the folding in `push_confirmed` is removed (a and b become a group, and deleting
/// removes the only real file).
#[test]
fn identity_aliases_are_folded_and_not_reported() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "a.bin", b"same"),
            place(&fs, "b.bin", b"same"),
            place(&fs, "c.bin", b"same"),
        ],
    );
    fs.set_file_identity(path("a.bin"), identity(1));
    fs.set_file_identity(path("b.bin"), identity(1));
    fs.set_file_identity(path("c.bin"), identity(2));

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(vec![root_of(ROOT, "work", &fs)], vec![], None, &collected);
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["a.bin", "c.bin"]]);

    // Without a different real file, no group is formed at all.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.bin", b"same"), place(&fs, "b.bin", b"same")],
    );
    fs.set_file_identity(path("a.bin"), identity(1));
    fs.set_file_identity(path("b.bin"), identity(1));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(vec![root_of(ROOT, "work", &fs)], vec![], None, &collected);
    let scan = scan_of(&job, &collected);
    assert!(
        scan.groups.is_empty(),
        "the same real file must not be reported as a duplicate: {:?}",
        group_names(&scan)
    );
}

/// If a reference and a search-target path with a different path are the same real file, they are
/// not grouped (the paths differ, so excluding by path would let it through). It is grouped with
/// a candidate that is a different real file, and the reference remains.
/// Fails when: the folding is removed / the candidate rather than the reference is kept when
/// folding.
#[test]
fn reference_alias_of_itself_is_not_reported() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            place(&fs, "alias.txt", b"content"),
            place(&fs, "real_copy.txt", b"content"),
        ],
    );
    let reference = reference_on(&fs, r"D:\ref\orig.txt", b"content");
    fs.set_file_identity(PathBuf::from(r"D:\ref\orig.txt"), identity(9));
    fs.set_file_identity(path("alias.txt"), identity(9));
    fs.set_file_identity(path("real_copy.txt"), identity(10));

    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["orig.txt", "real_copy.txt"]]);
    assert!(scan.groups[0].files[0].is_reference);

    // If the only counterpart is an alias, the whole group is discarded.
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "alias.txt", b"content")],
    );
    let reference = reference_on(&fs, r"D:\ref\orig.txt", b"content");
    fs.set_file_identity(PathBuf::from(r"D:\ref\orig.txt"), identity(9));
    fs.set_file_identity(path("alias.txt"), identity(9));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(
        vec![root_of(ROOT, "work", &fs)],
        vec![reference],
        None,
        &collected,
    );
    let scan = scan_of(&job, &collected);
    assert!(
        scan.groups.is_empty(),
        "an alias of the reference must not be grouped: {:?}",
        group_names(&scan)
    );
}

/// If the IDs differ, they are grouped as before. Files whose ID cannot be obtained (`None`) are
/// also grouped without being folded.
/// Fails when: `None`s are treated as identical and folded / files are folded although their IDs
/// differ.
#[test]
fn distinct_identities_still_pair() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.bin", b"same"), place(&fs, "b.bin", b"same")],
    );
    fs.set_file_identity(path("a.bin"), identity(1));
    fs.set_file_identity(path("b.bin"), identity(2));
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(vec![root_of(ROOT, "work", &fs)], vec![], None, &collected);
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["a.bin", "b.bin"]]);

    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![place(&fs, "a.bin", b"same"), place(&fs, "b.bin", b"same")],
    );
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let job = job_with(vec![root_of(ROOT, "work", &fs)], vec![], None, &collected);
    let scan = scan_of(&job, &collected);
    assert_eq!(group_names(&scan), vec![vec!["a.bin", "b.bin"]]);
}

// ---- In-session cache of hashes (#2565) ----

/// A `FileItem` with a modification time (eligible for the cache). `secs` is seconds since the
/// UNIX epoch.
fn dated_item(rel: &str, size: u64, secs: u64) -> FileItem {
    let p = path(rel);
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    let modified = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    FileItem::new(name, p, FileType::File, size, Some(modified), 0)
}

/// Scans once with a job that shares `cache`, and returns the result and the FS calls **added by
/// that scan**.
fn scan_with_cache(
    fs: &Arc<MockFileSystem>,
    cache: &Arc<DuplicateHashCache>,
) -> (DuplicateScan, Vec<CallLog>) {
    let before = fs.get_calls().len();
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let mut job = scan_job(fs, &collected);
    job.hash_cache = cache.clone();
    let (result, _) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok(), "{result:?}");
    let scan = collected.lock().unwrap().clone();
    (scan, fs.get_calls().split_off(before))
}

/// Whether `rel` was opened (either the head or the whole file) in that scan.
fn opened_in(calls: &[CallLog], rel: &str) -> bool {
    calls.iter().any(|c| match c {
        CallLog::OpenRead(p) | CallLog::OpenReadBounded(p, _) => *p == path(rel),
        _ => false,
    })
}

/// Three files of the same size that exceed the first 64 KiB (= they reach the 3rd stage). a and
/// b have the same content; c differs only at the end.
fn cached_fixture(fs: &MockFileSystem) {
    let size = PARTIAL_HASH_BYTES as usize + 1000;
    let mut a = vec![7u8; size];
    fs.set_read_data(path("a.bin"), a.clone());
    fs.set_read_data(path("b.bin"), a.clone());
    *a.last_mut().unwrap() = 8;
    fs.set_read_data(path("c.bin"), a);
}

fn cached_listing(fs: &MockFileSystem, secs: [u64; 3]) {
    let size = PARTIAL_HASH_BYTES + 1000;
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            dated_item("a.bin", size, secs[0]),
            dated_item("b.bin", size, secs[1]),
            dated_item("c.bin", size, secs[2]),
        ],
    );
}

/// A second scan that shares the same cache reads nothing at all (neither the head nor the whole
/// file) if the size and modification time have not changed, and the result is the same as the
/// first. It guards both that the cache is effective and that the answer does not change even
/// when it is.
#[test]
fn second_scan_reuses_hashes_without_reading() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    cached_fixture(&fs);
    cached_listing(&fs, [10, 20, 30]);
    let cache = Arc::new(DuplicateHashCache::new());

    let (first, first_calls) = scan_with_cache(&fs, &cache);
    assert_eq!(group_names(&first), vec![vec!["a.bin", "b.bin"]]);
    assert!(
        opened_in(&first_calls, "a.bin") && opened_in(&first_calls, "c.bin"),
        "the first scan reads: {first_calls:?}"
    );

    let (second, second_calls) = scan_with_cache(&fs, &cache);
    assert_eq!(group_names(&second), group_names(&first));
    for name in ["a.bin", "b.bin", "c.bin"] {
        assert!(
            !opened_in(&second_calls, name),
            "the second scan does not re-read {name}: {second_calls:?}"
        );
    }
}

/// Only the file whose listed modification time changed is re-read. The others are not read
/// (both reusing a stale value and re-reading everything fail).
#[test]
fn changed_modified_rehashes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    cached_fixture(&fs);
    cached_listing(&fs, [10, 20, 30]);
    let cache = Arc::new(DuplicateHashCache::new());
    scan_with_cache(&fs, &cache);

    cached_listing(&fs, [11, 20, 30]);
    let (second, calls) = scan_with_cache(&fs, &cache);
    assert_eq!(group_names(&second), vec![vec!["a.bin", "b.bin"]]);
    assert!(opened_in(&calls, "a.bin"), "a is re-read");
    assert!(!opened_in(&calls, "b.bin"), "b is not read: {calls:?}");
    assert!(!opened_in(&calls, "c.bin"), "c is not read: {calls:?}");
}

/// A listing without a modification time (`None`) is read every time, even when the cache is
/// shared. If a match were made without a timestamp, there would be no way to detect a change of
/// content.
#[test]
fn unknown_modified_never_uses_cache() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    cached_fixture(&fs);
    let size = PARTIAL_HASH_BYTES + 1000;
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            file_item("a.bin", size, 0),
            file_item("b.bin", size, 0),
            file_item("c.bin", size, 0),
        ],
    );
    let cache = Arc::new(DuplicateHashCache::new());
    scan_with_cache(&fs, &cache);

    let (second, calls) = scan_with_cache(&fs, &cache);
    assert_eq!(group_names(&second), vec![vec!["a.bin", "b.bin"]]);
    for name in ["a.bin", "b.bin", "c.bin"] {
        assert!(
            opened_in(&calls, name),
            "without a timestamp, {name} is re-read: {calls:?}"
        );
    }
}

/// The failure of a file that could not be read is not cached. Once it becomes readable on the
/// second scan, it is read and can be reported as a duplicate (if the failure were remembered as
/// a value, it would be missed forever even after being fixed).
#[test]
fn failed_hash_is_not_cached() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    fs.set_read_data(path("a.txt"), b"payload".to_vec());
    fs.set_read_data(path("b.txt"), b"payload".to_vec());
    // `ghost.txt` is put only in the listing and gets no read_data (= it cannot be opened).
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            dated_item("a.txt", 7, 10),
            dated_item("b.txt", 7, 20),
            dated_item("ghost.txt", 7, 30),
        ],
    );
    let cache = Arc::new(DuplicateHashCache::new());
    let (first, _) = scan_with_cache(&fs, &cache);
    assert_eq!(first.unreadable_files, 1);

    fs.set_read_data(path("ghost.txt"), b"payload".to_vec());
    let (second, calls) = scan_with_cache(&fs, &cache);
    assert!(
        opened_in(&calls, "ghost.txt"),
        "the failure is not remembered and the file is read: {calls:?}"
    );
    assert_eq!(second.unreadable_files, 0);
    assert_eq!(
        group_names(&second),
        vec![vec!["a.txt", "b.txt", "ghost.txt"]]
    );
}

/// A reference file is re-read every time, even through the cache (pre-PR self-review high).
///
/// The size and modification time of a reference are a copy of the pane's listing and are not
/// re-enumerated within the job. If the content of the reference changes while the listing stays
/// stale, the cache would match on the old values and offer **a file identical to the old
/// content as a "duplicate of the reference"** as a deletion candidate. Here the listed values
/// are left as they are while only the content is swapped, and we check that no group forms.
#[test]
fn reference_is_reread_even_when_its_listed_metadata_is_unchanged() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let reference_fs = Arc::new(MockFileSystem::new(vec![]));
    let reference_path = PathBuf::from(r"R:\ref\orig.txt");
    fs.set_read_data(path("copy.txt"), b"wanted".to_vec());
    fs.set_directory_listing(PathBuf::from(ROOT), vec![dated_item("copy.txt", 6, 10)]);
    let mut reference = reference_on(&reference_fs, r"R:\ref\orig.txt", b"wanted");
    reference.candidate.modified =
        Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10));
    let stale_listing = reference.candidate.clone();
    let cache = Arc::new(DuplicateHashCache::new());

    let scan_once = |reference: DuplicateReference| {
        let collected = Arc::new(Mutex::new(DuplicateScan::default()));
        let mut job = job_with(
            vec![root_of(ROOT, "work", &fs)],
            vec![reference],
            None,
            &collected,
        );
        job.hash_cache = cache.clone();
        scan_of(&job, &collected)
    };

    let first = scan_once(reference);
    assert_eq!(group_names(&first), vec![vec!["orig.txt", "copy.txt"]]);

    // Only the content of the reference changes (same size). The pane's listing stays stale.
    reference_fs.set_read_data(reference_path.clone(), b"WANTED".to_vec());
    let before = reference_fs.get_calls().len();
    let second = scan_once(DuplicateReference {
        candidate: stale_listing,
        fs: reference_fs.clone(),
    });
    let calls = reference_fs.get_calls().split_off(before);
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, CallLog::OpenReadBounded(p, _) if *p == reference_path)),
        "the reference is re-read: {calls:?}"
    );
    assert!(
        second.groups.is_empty(),
        "a file with the old content must not become a duplicate of the reference: {:?}",
        group_names(&second)
    );
}

/// Even in a group that contains a target whose head alone cannot be read (#1094), the second
/// scan does not re-read the whole file, and both the result and the progress reached are the
/// same as the first. This group mixes "candidates whose head matches" with "candidates whose
/// head does not match but which match on the whole file", so this also checks that the
/// bookkeeping is complete per candidate.
#[test]
fn whole_group_fallback_reuses_whole_hashes() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let size = PARTIAL_HASH_BYTES + 200;
    let data = vec![b'r'; size as usize];
    for name in ["a.bin", "b.bin", "c.bin"] {
        fs.set_read_data(path(name), data.clone());
    }
    fs.set_bounded_read_too_large(path("a.bin"));
    fs.set_directory_listing(
        PathBuf::from(ROOT),
        vec![
            dated_item("a.bin", size, 10),
            dated_item("b.bin", size, 20),
            dated_item("c.bin", size, 30),
        ],
    );
    let cache = Arc::new(DuplicateHashCache::new());
    let (first, _) = scan_with_cache(&fs, &cache);
    assert_eq!(group_names(&first), vec![vec!["a.bin", "b.bin", "c.bin"]]);

    let before = fs.get_calls().len();
    let collected = Arc::new(Mutex::new(DuplicateScan::default()));
    let mut job = scan_job(&fs, &collected);
    job.hash_cache = cache.clone();
    let (result, seen) = run(&job, &AtomicBool::new(false));
    assert!(result.is_ok(), "{result:?}");
    let calls = fs.get_calls().split_off(before);
    assert!(
        !calls.iter().any(|c| matches!(c, CallLog::OpenRead(_))),
        "the second scan does not re-read the whole file: {calls:?}"
    );
    let second = collected.lock().unwrap().clone();
    assert_eq!(group_names(&second), group_names(&first));
    assert_eq!(second.unreadable_files, 0);

    let last = seen
        .iter()
        .rfind(|i| i.byte_scope == ByteProgressScope::Job)
        .expect("there should be byte progress");
    assert_eq!(last.processed_bytes, size * 3);
    assert_eq!(last.processed_items, 3);
}
