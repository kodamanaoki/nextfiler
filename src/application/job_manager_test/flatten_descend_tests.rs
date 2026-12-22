//! Verification of gathering every level under a marked folder in a flatten copy / flatten move
//! (#1984).
//!
//! This continues [`flatten_tests`](super::flatten_tests), which looks only at the placement; this
//! file looks at the **collection**. There are three subjects:
//!
//! - Submitting one folder becomes n items for the files under it (= the job layer descended).
//! - The names built by descending **reach the FS boundary**. A failure in which only the side
//!   that builds the names is correct and nobody uses them cannot be caught without checking here.
//! - How things that are not descended into (a reparse point, a branch whose enumeration failed,
//!   an item whose entity is not a folder) and things that cannot be fully descended (a spelling
//!   that cannot be folded, an abort) are handled. **What was not descended into goes onto the
//!   list** (#1904) — if it is not put there here, nobody puts it there, so it becomes a silent
//!   miss.
//!
//! The expansion happens **before** `group_transfer_items`, so the same sequence of items flows
//! for both a native transfer (the same Arc) and streaming (a different Arc). The default is to
//! look at the native route, and only the denominator (#904 / #1234) is looked at on the streaming
//! side — only that side has `total_items`.

use super::super::{
    CopyJob, FileJob, FilteredDeleteScan, FilteredDeleteScanJob, JobContext, MoveJob,
};
use crate::domain::error::AppError;
use crate::domain::file_system::{
    Descend, FileItem, FileSystem, FileType, ProgressInfo, RelativeLocation, SubtreeFilter,
    TransferSource, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The default separator (`_`). The interpretation through the settings is checked on the
/// `domain::config` side.
const SEP: char = crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

/// A Windows directory junction (`FILE_ATTRIBUTE_REPARSE_POINT`).
const REPARSE: u32 = 0x0000_0400;

/// The location the list carried. Written with the local search separator (`\`). An empty string
/// means "no location" (= a normal folder list; the main use in this Issue).
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

fn leaf(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// One marked **folder**. The same form that `apply_placement` builds with `Flatten` (the location
/// is folded into the name, and the descent instruction is attached on top of that).
fn marked_dir(path: &str, joined: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
        .remove(0)
        .with_flattened_name(rel(joined).as_ref(), &name, SEP)
        .with_descend(Some(Descend::Flatten { separator: SEP }))
}

/// One marked **file**. No descent instruction is attached (`apply_placement` attaches it only to
/// directories).
fn marked_file(path: &str, joined: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
        .remove(0)
        .with_flattened_name(rel(joined).as_ref(), &name, SEP)
}

/// One folder with the mask of a held filter (#2229). No `descend` is attached (the form in which
/// a folder is selected in a normal copy / move and only what is under it is narrowed by the
/// matching words).
fn masked_dir(path: &str, mask: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_subtree(Some(SubtreeFilter::Include(mask.to_string())))
}

/// One folder of a flatten copy / flatten move with a mask (both `descend` and `mask` attached).
fn masked_flatten_dir(path: &str, mask: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_descend(Some(Descend::Flatten { separator: SEP }))
        .with_subtree(Some(SubtreeFilter::Include(mask.to_string())))
}

/// One folder for which a lift (#1439) was instructed. The name is not folded.
fn lifted_dir(path: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_descend(Some(Descend::Lift))
}

/// Sets up `dir` as a folder that has `children` (`(name, whether it is a directory)`).
fn put_dir(mock: &MockFileSystem, dir: &str, children: &[(&str, bool)]) {
    put_dir_with(
        mock,
        dir,
        &children
            .iter()
            .map(|(name, is_dir)| (*name, *is_dir, 0u32))
            .collect::<Vec<_>>(),
    );
}

/// The form of [`put_dir`] that can also specify the attributes of the children (for reproducing a
/// reparse point).
fn put_dir_with(mock: &MockFileSystem, dir: &str, children: &[(&str, bool, u32)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = children
        .iter()
        .map(|(name, is_dir, attributes)| {
            let path = dir.join(name);
            if !*is_dir {
                mock.set_read_data(path.clone(), b"x".to_vec());
            }
            FileItem::new(
                (*name).to_string(),
                path,
                if *is_dir {
                    FileType::Directory
                } else {
                    FileType::File
                },
                1,
                None,
                *attributes,
            )
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

fn copy_job(items: Vec<TransferSource>, dest_fs: &Arc<dyn FileSystem>) -> CopyJob {
    CopyJob {
        probe_sources: Vec::new(),
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

fn move_job(items: Vec<TransferSource>, dest_fs: &Arc<dyn FileSystem>) -> MoveJob {
    MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
    }
}

/// Runs one job (progress is discarded, no cancellation, and the overwrite choice is always
/// "overwrite").
fn run_job(job: impl FileJob) -> Result<(), AppError> {
    run_job_watching(job, &|_| {}, false).0
}

/// Runs a job and returns the result and **the list of items that were not carried** (#1904) as
/// `(source, kind)`.
fn run_job_report(job: impl FileJob) -> (Result<(), AppError>, Vec<(PathBuf, UnfinishedKind)>) {
    let (res, unfinished) = run_job_unfinished(job);
    (
        res,
        unfinished
            .into_iter()
            .map(|item| (item.src, item.kind))
            .collect(),
    )
}

/// Returns the rows of the list **whole** (for when the placement is also wanted).
fn run_job_unfinished(job: impl FileJob) -> (Result<(), AppError>, Vec<UnfinishedItem>) {
    run_job_watching(job, &|_| {}, false)
}

/// A run in which progress can be observed and cancellation can be specified in advance.
fn run_job_watching(
    job: impl FileJob,
    progress: &(dyn Fn(ProgressInfo) + Send + Sync),
    cancelled: bool,
) -> (Result<(), AppError>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(cancelled);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx
        .transfer_report
        .borrow_mut()
        .take()
        .map(|r| r.unfinished)
        .unwrap_or_default();
    (res, report)
}

/// The sequence of `(source path list, destination)` of the `CopyItems` recorded on `fs`.
fn copied(fs: &MockFileSystem) -> Vec<(Vec<PathBuf>, PathBuf)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CopyItems(srcs, dest) => Some((srcs.clone(), dest.clone())),
            _ => None,
        })
        .collect()
}

/// The sequence of `(source path list, destination)` of the `MoveItems` recorded on `fs`.
fn moved(fs: &MockFileSystem) -> Vec<(Vec<PathBuf>, PathBuf)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::MoveItems(srcs, dest) => Some((srcs.clone(), dest.clone())),
            _ => None,
        })
        .collect()
}

/// The sequence of destination names that `fs` received in transfers (one per call).
fn dest_names(fs: &MockFileSystem) -> Vec<Vec<Option<String>>> {
    fs.transfer_dest_names.lock().unwrap().clone()
}

/// The directories that `fs` enumerated (= where it descended).
fn listed(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::ListDirectory(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

// ---- Descending ----

/// **The core of this Issue.** When a folder is marked in a normal folder list, the files at every
/// level under it each become one item and line up directly under the destination. No container is
/// created.
///
/// Fails when: it does not descend (the folder is passed to the FS as a single item, and
/// `D:\out\img` is created).
#[test]
fn a_marked_folder_becomes_one_item_per_descendant_file() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("y.png", false)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\img\\y.png"),
                PathBuf::from("C:\\proj\\img\\a\\x.png"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "not the folder but the files under it are passed one by one directly under the destination"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![
            Some("img_y.png".to_string()),
            Some("img_a_x.png".to_string()),
        ]],
        "the name, with the container's name kept at the head and the location under it folded with the separator, reaches the FS boundary"
    );
}

/// If the list carries a location (search results), that location is attached **even further at
/// the head** of the folded name.
///
/// The origin stays the origin of the list, and the marked folder remains in the name as one level
/// along the way.
///
/// Fails when: the source's name is used for the container's name instead of `dest_name` (the name
/// folded by #1479) — it becomes `img_a_x.png`, and the path to a collision with a same-named file
/// in another folder returns.
#[test]
fn the_listing_location_stays_at_the_head_of_the_folded_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\src\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\src\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\src\\img", "src", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert_eq!(
        dest_names(&fs),
        vec![vec![Some("src_img_a_x.png".to_string())]],
        "fold in the order list location → container name → location under it → file name"
    );
}

/// The same for a move. **Fixing only the copy and forgetting the move** is the most common way
/// to slip in a feature that has paired verbs (and is also the reason `new_name` was added to
/// `move_one` in #1479).
///
/// Fails when: the expansion is forgotten in `MoveJob::execute`.
#[test]
fn move_carries_the_descended_names_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\a\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "in a move too, the files under it are passed one by one"
    );
    assert_eq!(dest_names(&fs), vec![vec![Some("img_a_x.png".to_string())]]);
}

/// A file marked alongside a folder **stays in the same column**, with its own placement.
///
/// The subject here is that **the columns do not shift**. When a folder swells to n items, if the
/// positions of the files before and after it shift, files are placed under names the user did not
/// choose.
///
/// Fails when: the expansion result is moved to the end / the order is rebuilt.
#[test]
fn a_file_beside_a_marked_folder_keeps_its_own_slot() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\before.txt"), b"b".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\after.txt"), b"a".to_vec());
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);

    run_job(copy_job(
        vec![
            marked_file("C:\\proj\\before.txt", "", &fs_dyn),
            marked_dir("C:\\proj\\img", "", &fs_dyn),
            marked_file("C:\\proj\\after.txt", "", &fs_dyn),
        ],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\before.txt"),
                PathBuf::from("C:\\proj\\img\\y.png"),
                PathBuf::from("C:\\proj\\after.txt"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "the expansion happens at the position where that item was"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None, Some("img_y.png".to_string()), None]],
        "a file with no location keeps its slot with the source's name as is (`None`)"
    );
}

// ---- Not descending ----

/// A reparse point (junction) below the origin is not descended into, and is **put on the list as
/// an item that was not carried** (#1516 / #1904).
///
/// Following a junction that points to its own ancestor makes the enumeration never end. But if it
/// were dropped silently, the user could not notice that a feature that said it "gathers every
/// level under it" had missed part of it — `log::warn!` is read by nobody. This is the same
/// treatment as `copy_one_item` applying `note_skipped` to a link it did not descend into, and
/// **if it is not put on the list here, nobody puts it there** (the items after the expansion are
/// all files, so the transfer side does not know the link exists).
///
/// Fails when: `is_reparse_point()` is not looked at (the infinite descent returns) / it is looked
/// at but not put on the list.
#[test]
fn a_skipped_reparse_point_is_reported_as_not_transferred() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_with(
        &fs,
        "C:\\proj\\img",
        &[("y.png", false, 0), ("link", true, REPARSE)],
    );
    // Content is also placed at the link target so that it is evident if it was descended into.
    put_dir(&fs, "C:\\proj\\img\\link", &[("trapped.png", false)]);

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\y.png")],
            PathBuf::from("D:\\out"),
        )],
        "`trapped.png` inside the link does not become an item"
    );
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\img\\link"),
            UnfinishedKind::Skipped
        )],
        "the link that was not descended into remains on the list"
    );
}

/// A subfolder whose enumeration failed is **given up on only there and put on the list**, and the
/// sibling files are carried.
///
/// If one failure dropped the whole selection, even the rest that could have been carried would
/// no longer be carried. Yet if it were skipped silently, one could not notice that the whole
/// subtree had vanished.
///
/// Fails when: the whole job is dropped on an enumeration failure / it is skipped without being
/// put on the list / the siblings are dropped too.
#[test]
fn a_subtree_that_cannot_be_listed_is_reported_and_its_siblings_still_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `broken` appears in the enumeration result as a directory, but its content is not
    // registered (= `list_directory` fails with `PathNotFound`).
    put_dir(&fs, "C:\\proj\\img", &[("broken", true), ("y.png", false)]);

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even with a branch that cannot be enumerated");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\y.png")],
            PathBuf::from("D:\\out"),
        )],
        "the sibling file is carried as is"
    );
    let (src, kind) = report
        .first()
        .expect("the list is empty (the enumeration failure has vanished)")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\proj\\img\\broken"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "a branch that could not be enumerated is \"meant to be carried but could not be\": {kind:?}"
    );
}

/// An item whose entity could not be fetched is **not carried and is put on the list** (PR#2027
/// review P2).
///
/// If it were passed through as is, when `get_item` failed only temporarily, **the whole folder
/// would be carried with its hierarchy** — the later `copy_items_partial` /
/// `move_items_partial` are separate calls and can succeed. What the user asked for was flattening,
/// but the opposite would be done. For a move it is worse still: even the container that was meant
/// to remain would be moved, and since the submission side drops the restore destination because
/// of the descent, it cannot be undone.
///
/// Fails when: an item that could not be fetched is pushed as is onto `expanded`.
#[test]
fn a_source_that_cannot_be_read_is_reported_instead_of_carried_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);
    // The entity exists as a folder, but only `get_item` fails (reproducing a temporary failure).
    fs.set_get_item_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

    let (res, report) = run_job_report(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even when there is nothing else to carry");

    assert!(
        moved(&fs).is_empty(),
        "the folder is being carried with its hierarchy: {:?}",
        moved(&fs)
    );
    let (src, kind) = report
        .first()
        .expect("the list is empty (the failure has vanished)")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\proj\\img"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "an item that could not be fetched is \"meant to be carried but could not be\": {kind:?}"
    );
}

/// A row that was not descended into brings back, as its placement, **the already-folded prefix
/// up to that point** (#1984).
///
/// When retrying from the list, `transfer_report_controller::retry_sources` folds this sequence
/// onto the head of the name to make the destination name. If it were left empty, only the retry
/// would lose the prefix (`link` instead of `img_a_link`), and this feature could no longer
/// prevent a collision with a same-named file in another folder.
///
/// Fails when: `rel_dir` is left empty / its own name is included in the prefix (attached twice).
#[test]
fn a_skipped_row_carries_the_folded_prefix_of_its_branch() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir_with(
        &fs,
        "C:\\proj\\img\\a",
        &[("link", true, REPARSE), ("broken", true, 0)],
    );
    // `broken` appears in the enumeration result but its content is not registered =
    // `list_directory` fails.

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the copy should succeed");

    let placed: Vec<(String, Vec<String>)> = unfinished
        .iter()
        .map(|item| (item.name.clone(), item.rel_dir.clone()))
        .collect();
    assert_eq!(
        placed,
        vec![
            // A link that was not descended into: the prefix is "the container's name → the
            // location up to there". It does not include its own name.
            ("link".to_string(), vec!["img".to_string(), "a".to_string()]),
            // A branch whose enumeration failed: the prefix is the sequence with its own name
            // (`broken`) dropped.
            (
                "broken".to_string(),
                vec!["img".to_string(), "a".to_string()]
            ),
        ],
        "the already-folded prefix must be brought back"
    );
}

/// If the enumeration of the marked folder **itself** fails, the row in the list has no prefix
/// (#2233).
///
/// A retry (`transfer_report_controller::descended_retry`) reads a row with an empty `rel_dir` as
/// "the origin itself", and takes the container's destination name from the one at submission time
/// (`owner.dest_name`). If `[img]` were given here, `img_img`, which folds `img` + its own name
/// `img`, would become the container's destination name, and the re-expanded file would be placed
/// as `img_img_x.png`. Likewise for an origin whose list carried a location (`proj_img`), it would
/// become `proj_img_img`. It is aligned to the same form as the row of a `get_item` failure.
/// The counterpart on the reader side is
/// `transfer_report_controller_tests::a_descending_origin_retries_with_the_descent_intact` /
/// `a_descending_origin_keeps_the_folded_container_name` (built on the premise of an empty
/// `rel_dir`).
///
/// Fails when: `[base]` is pushed onto `rel_dir` even for an enumeration failure of the origin
/// itself / the failure of the origin is pushed as 2 or more rows.
#[test]
fn flatten_root_listing_failure_is_recorded_without_a_prefix() {
    for joined in ["", "proj"] {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let fs_dyn: Arc<dyn FileSystem> = fs.clone();
        fs.mark_as_dir(PathBuf::from("C:\\proj\\img"));
        // Make only the enumeration fail (`get_item` succeeds via `mark_as_dir`).
        fs.set_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

        let (res, unfinished) = run_job_unfinished(copy_job(
            vec![marked_dir("C:\\proj\\img", joined, &fs_dyn)],
            &fs_dyn,
        ));
        res.expect("the job should succeed even when there is nothing else to carry");

        assert_eq!(
            unfinished.len(),
            1,
            "the failure of the origin is one row: {unfinished:?}"
        );
        let item = &unfinished[0];
        assert_eq!(item.src, PathBuf::from("C:\\proj\\img"));
        assert!(
            matches!(item.kind, UnfinishedKind::Failed { .. }),
            "an origin that could not be enumerated is \"meant to be carried but could not be\": {:?}",
            item.kind
        );
        assert_eq!(
            item.rel_dir,
            Vec::<String>::new(),
            "an enumeration failure of the origin itself has no prefix (location {joined:?})"
        );
    }
}

/// For enumeration, **the abort token is passed all the way to the FS** (PR#2027 review P2).
///
/// `collect_directory` calls `list_directory(.., None)`, so the token can be looked at only
/// **after** the enumeration of one directory has finished. If it does not stop in the middle of
/// enumerating a huge single directory or a cloud, it is no abort of the enumeration cost that the
/// Issue is concerned with.
///
/// What is checked here is only "whether it is passed". **How it takes effect after arriving is
/// the contract of each FS**, and `local_filesystem::query` looks at it inside the enumeration
/// loop.
///
/// Fails when: reverted to `collect_directory` (which does not pass the token).
#[test]
fn the_enumeration_hands_the_cancellation_token_to_the_filesystem() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("y.png", false)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    let supplied = fs.list_cancel_supplied.lock().unwrap().clone();
    assert_eq!(
        supplied,
        vec![true, true],
        "both levels descended are enumerated with the token"
    );
}

/// Even if the list says "folder", **it does not descend if the entity is not a folder**.
///
/// The snapshot of the list becomes stale by the time of submission (it has been replaced by a
/// file of the same name, etc.). In that case the descent instruction is ignored, the item is
/// carried as is, and it is left to the later stage — if it were dropped from the selection here,
/// what the user chose would silently shrink.
///
/// Fails when: the instruction is swallowed whole and `list_directory` is called (enumerating a
/// file fails, and the one item that could have been carried is not carried).
#[test]
fn a_stale_entry_that_is_not_a_folder_is_carried_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `mark_as_dir` is not called = `get_item` returns it as a file.
    fs.set_read_data(PathBuf::from("C:\\proj\\img"), b"x".to_vec());

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img")],
            PathBuf::from("D:\\out"),
        )],
        "the item itself is carried as is"
    );
    assert!(
        listed(&fs).is_empty(),
        "it must not try to enumerate a file: {:?}",
        listed(&fs)
    );
}

/// A folder with no file under it at all produces no item (= no empty container remains at the
/// destination).
///
/// Fails when: the subfolder itself is made an item (an empty folder appears at the destination).
#[test]
fn an_empty_marked_folder_contributes_no_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("empty", true)]);
    put_dir(&fs, "C:\\proj\\img\\empty", &[]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("it should succeed even with nothing to carry");

    assert!(
        copied(&fs).is_empty(),
        "nothing is transferred (and no empty container is created either): {:?}",
        copied(&fs)
    );
}

/// A child whose folded form would be a spelling that cannot be a name at the destination is
/// placed directly under the destination **under the source's name as is**.
///
/// Rather than half-formatting it and writing it under a different name, it is safer to fall back
/// to the placement as before and leave a same-name collision to the overwrite confirmation (the
/// same stance as `with_rel_dir` / `with_flattened_name`).
///
/// Fails when: it is built without going through `is_generatable_name`, producing a name Windows
/// does not allow.
#[test]
fn an_unfoldable_descendant_falls_back_to_its_own_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // Windows does not allow `?` in a file name. A location that came from an FS that can put `?`
    // in a name (a cloud) becomes, when folded, a spelling that cannot be a name at the
    // destination.
    put_dir(&fs, "C:\\proj\\img", &[("a?b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a?b", &[("x.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    // **First check that what was carried is the child.** If only the destination name were looked
    // at, even letting the descent itself pass through (the one folder is passed with
    // `dest_name: None`) would give the same `vec![vec![None]]`, and the test would slip through
    // green.
    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\img\\a?b\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "the file in the place descended to is being carried"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None]],
        "a child that cannot be folded is `None` = the source's name as is"
    );
}

// ---- Abort and denominator ----

/// Enumeration can be aborted. It must not become "unstoppable" on a huge cloud tree (#445).
///
/// **What is checked is that "enumeration was not done even once".** "It returned as aborted" is
/// not enough — even if the expansion is let through, the transfer after it returns the same abort,
/// so the test stays green (in fact, even mutating `expand_descended` to a no-op did not fail the
/// test with only a check of the return value).
///
/// Fails when: the abort token is not looked at in the enumeration loop.
#[test]
fn the_expansion_is_cancellable() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("y.png", false)]);

    let (res, _) = run_job_watching(
        copy_job(vec![marked_dir("C:\\proj\\img", "", &fs_dyn)], &fs_dyn),
        &|_| {},
        true,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "it returns as aborted: {res:?}"
    );
    assert_eq!(
        listed(&fs),
        Vec::<PathBuf>::new(),
        "if already aborted, it does not descend even one level"
    );
    assert!(
        copied(&fs).is_empty(),
        "nothing has been transferred: {:?}",
        copied(&fs)
    );
}

/// **The denominator of the transfer progress is the number of files after expansion** (#904 /
/// #1234).
///
/// One folder was submitted, but 3 files are carried. If the denominator stayed at 1, the progress
/// would reach 100% at the first item and not move from there.
///
/// It is checked with a **different Arc** (= the streaming route) because only
/// `cross_fs_copy_items` builds `total_items` — on the native route the shell holds the
/// denominator.
///
/// Fails when: the expansion is moved after the grouping / the count at submission time rather
/// than `srcs` is used as the denominator.
#[test]
fn the_progress_denominator_counts_the_descended_files() {
    let src = Arc::new(MockFileSystem::new(vec![]));
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    put_dir(
        &src,
        "C:\\proj\\img",
        &[("a", true), ("y.png", false), ("z.png", false)],
    );
    put_dir(&src, "C:\\proj\\img\\a", &[("x.png", false)]);

    let totals = std::sync::Mutex::new(Vec::new());
    let watch = |info: ProgressInfo| {
        if info.processed_items > 0 {
            totals.lock().unwrap().push(info.total_items);
        }
    };
    run_job_watching(
        copy_job(vec![marked_dir("C:\\proj\\img", "", &src_fs)], &dest_fs),
        &watch,
        false,
    )
    .0
    .expect("the copy should succeed");

    let totals = totals.lock().unwrap().clone();
    assert!(
        !totals.is_empty(),
        "no transfer progress has arrived at all"
    );
    assert!(
        totals.iter().all(|t| *t == 3),
        "the denominator is 3, the number of files after expansion: {totals:?}"
    );
}

// ---- Carrying the position at the source under the real name (#2033) ----

/// Sets up a folder with the real name and the real path specified separately (#2033).
///
/// [`put_dir`] builds the path with `Path::join`, so **it can only create an FS in which the
/// spelling and the real name match**. The boundary path of a URL-type cloud (SharePoint /
/// OneDrive / Dropbox) is percent-encoded, and only `FileItem::name` is the decoded real name —
/// without being able to create that mismatch, the subject of this Issue cannot be measured.
fn put_dir_named(mock: &MockFileSystem, dir: &str, children: &[(&str, &str, bool)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = children
        .iter()
        .map(|(name, path, is_dir)| {
            let path = PathBuf::from(*path);
            if !*is_dir {
                mock.set_read_data(path.clone(), b"x".to_vec());
            }
            FileItem::new(
                (*name).to_string(),
                path,
                if *is_dir {
                    FileType::Directory
                } else {
                    FileType::File
                },
                1,
                None,
                0,
            )
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

/// Runs a job and returns the results (#560 / #2033) that are handed to the Undo foundation.
fn run_job_undo(job: impl FileJob) -> crate::application::job_manager::TransferUndoInfo {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx).expect("the job should succeed");
    ctx.transfer_undo
        .borrow_mut()
        .take()
        .expect("the transfer job writes out the results")
}

/// Looks up the position at the source `(relative hierarchy, name)`. `None` means "cannot be
/// derived".
fn origin_of_src(
    info: &crate::application::job_manager::TransferUndoInfo,
    src: &str,
) -> Option<(Vec<String>, String)> {
    let placed = info
        .descended_placements
        .get(Path::new(src))
        .unwrap_or_else(|| panic!("the placement of the carried item {src} was not pushed"));
    placed
        .origin
        .as_ref()
        .map(|o| (o.rel_dir.clone(), o.name.clone()))
}

/// **The subject of this Issue.** The position at the source is pushed **under the real name, not
/// the spelling** (#2033).
///
/// Even when the boundary path is percent-encoded (`Photo Album` is `Photo%20Album`, `資料.txt` is
/// `%E8%B3%87%E6%96%99.txt`), the `FileItem::name` returned by the enumeration is the decoded real
/// name, so by picking it up at expansion time the restore destination can be built without ever
/// reading the spelling.
///
/// Fails when: reverted to a form that splits the path's spelling and pushes it — `Photo%20Album`
/// is passed to `ensure_dest_subdir` as a real name, and Graph creates a folder containing `%` and
/// returns success. It becomes **"restored to a different place while claiming success", which is
/// worse than "cannot be restored"**.
#[test]
fn the_origin_is_recorded_with_decoded_real_names() {
    const BASE: &str = "https://tenant.sharepoint.com/sites/Team/Shared%20Documents";
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let album = format!("{BASE}/Photo%20Album");
    let file = format!("{album}/%E8%B3%87%E6%96%99.txt");
    put_dir_named(&fs, BASE, &[("Photo Album", &album, true)]);
    put_dir_named(&fs, &album, &[("資料.txt", &file, false)]);
    // The real name of the marked folder itself is taken from `get_item` (a re-fetch, not the
    // enumeration). Graph puts the decoded name in the API response, so this value, which cannot
    // be derived from the spelling, is obtained there.
    fs.set_item_name(PathBuf::from(BASE), "Shared Documents");

    let marked = TransferSource::all_from(
        vec![PathBuf::from(BASE)],
        vec!["Shared Documents".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_descend(Some(Descend::Flatten { separator: SEP }));
    let info = run_job_undo(move_job(vec![marked], &fs_dyn));

    assert_eq!(
        origin_of_src(&info, &file),
        Some((
            vec!["Shared Documents".to_string(), "Photo Album".to_string()],
            "資料.txt".to_string()
        )),
        "both the hierarchy and the name are decoded real names (`%20` / `%E8%B3%87%E6%96%99` must not be mixed in)"
    );
}

/// The head of the position at the source is **the real name of the marked folder**, not the
/// folded name (#2033).
///
/// Fails when: `folded_prefix` is reused — it is built from `dest_name` (a synthesized name such
/// as `src_img` when the list carries a location), so the restore destination becomes a folder
/// name that does not exist.
#[test]
fn the_origin_starts_at_the_marked_folders_real_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\img\\a\\x.png"),
        Some((
            vec!["img".to_string(), "a".to_string()],
            "x.png".to_string()
        )),
        "the origin is the parent of the marked folder. The real name of the folder itself remains as its first level"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("img_a_x.png".to_string()),
        "the forward direction (for Redo) is the folded name — both directions are carried in the same slot"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .map(|p| p.top_src.clone()),
        Some(PathBuf::from("C:\\proj\\img")),
        "the boundary path of the top-level item that was submitted, for the tag follow-up (#1319) to tie to the table at submission time"
    );
}

/// **The source of an item whose list carries a location cannot be derived** (#2033).
///
/// The restore destination (`PendingTransfer::src_dir`) is "the place where the selected items
/// were lined up", so unless the marked folder is directly under it, `[real name] + sub_dirs` is
/// not relative to the restore destination. An item descended from a list that carries a location
/// (search / tag aggregation) falls under this, and can be recognized by `dest_name` being
/// filled in.
///
/// Fails when: the origin of the list is ignored and pushed — `C:\proj\src\img\a\x.png` would be
/// restored to `C:\proj\img\a\`, **restoring into a different hierarchy while claiming success**.
/// "Could not be derived" must not be turned into a default place (#1947).
#[test]
fn an_item_from_a_listing_with_a_location_has_no_derivable_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\src\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\src\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\proj\\src\\img", "src", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\src\\img\\a\\x.png"),
        None,
        "the restore destination cannot be derived for an item descended from a list that carries a location"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\src\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("src_img_a_x.png".to_string()),
        "the forward direction can be derived — only the source side cannot"
    );
}

/// A **plain file** marked alongside a folder also claims its source under its own real name
/// (#2033).
///
/// The `Flatten` arm of `apply_placement` attaches the descent instruction only to directories, so
/// this is the ordinary configuration in actual use. Fails when: the placement is pushed only for
/// the expanded children — the plain file does not appear in the results, and the recording side,
/// with "irreversible if even one cannot be fetched", **drops the Undo of the whole batch**.
#[test]
fn a_loose_file_beside_a_marked_folder_records_its_own_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("x.png", false)]);
    fs.set_read_data(PathBuf::from("C:\\proj\\top.txt"), b"x".to_vec());

    let info = run_job_undo(move_job(
        vec![
            marked_dir("C:\\proj\\img", "", &fs_dyn),
            marked_file("C:\\proj\\top.txt", "", &fs_dyn),
        ],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\top.txt"),
        Some((Vec::new(), "top.txt".to_string())),
        "an item that was not descended into stays directly under the restore destination"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\top.txt"))
            .and_then(|p| p.dest_name.clone()),
        None,
        "it was not folded, so there is no forward rename either"
    );
}

/// A transfer with no descent instruction at all does not push placements (#2033).
///
/// The recording side reads it only when `PendingTransfer::descended` is set, so no cost is paid
/// there. Fails when: it always pushes — in a huge ordinary transfer, a map that nobody reads
/// swells to the number of items.
#[test]
fn a_transfer_without_any_descent_records_no_placements() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\top.txt"), b"x".to_vec());

    let info = run_job_undo(move_job(
        vec![marked_file("C:\\proj\\top.txt", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert!(
        info.descended_placements.is_empty(),
        "a conventional transfer goes through a route that differs by not even one byte"
    );
}

/// A copy also pushes the same placement (#2033).
///
/// The Undo of a copy sends the destination to the Recycle Bin, so no restore destination is
/// needed, but **Redo needs the forward placement** — the placement at submission time points to
/// the folder before expansion and cannot be looked up from the files after expansion.
/// Fails when: only the move is fixed and the copy is forgotten (the most common way to slip in
/// this feature).
#[test]
fn copy_records_the_same_placements_as_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false)]);

    let info = run_job_undo(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\img\\a\\x.png"),
        Some((
            vec!["img".to_string(), "a".to_string()],
            "x.png".to_string()
        ))
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\proj\\img\\a\\x.png"))
            .and_then(|p| p.dest_name.clone()),
        Some("img_a_x.png".to_string())
    );
}

// ---- Cleanup of source folders that became empty (#2029) ----

/// The call order of `RemoveEmptyDir` recorded on `fs` (= the order tried).
fn removed(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::RemoveEmptyDir(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

/// **The core of this Issue.** After a move has finished carrying, the source folders opened by
/// the descent are deleted in order from the deepest.
///
/// If the parent were tried first, child folders would still remain (the primitive of
/// `remove_empty_dir` always fails unless the folder is empty), so it would always fail.
///
/// Fails when: the cleanup is not called at all / it is tried in shallow order (enumeration order)
/// as is.
#[test]
fn move_removes_the_opened_source_folders_deepest_first() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the move should succeed");

    assert_eq!(
        removed(&fs),
        vec![
            PathBuf::from("C:\\proj\\img\\a\\b"),
            PathBuf::from("C:\\proj\\img\\a"),
            PathBuf::from("C:\\proj\\img"),
        ],
        "the cleanup must be tried in order from the deepest"
    );
}

/// In a copy the source correctly remains, so the cleanup of the opened source folders is never
/// called.
///
/// Fails when: `remove_emptied_sources` is also called from `CopyJob::execute`.
#[test]
fn copy_leaves_the_opened_source_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    run_job(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert!(
        removed(&fs).is_empty(),
        "a copy does not go and delete the source folders: {:?}",
        removed(&fs)
    );
}

/// Even if `remove_empty_dir` returns `Err` for a folder that is not empty, the cleanup of the
/// other folders continues (the job itself is not made to fail either).
///
/// Fails when: it aborts at the first `Err` (the remaining folders are not tried) / the job's
/// result becomes `Err` (a failure because the folder is not empty is correct behavior, and does
/// not even warrant a warning).
#[test]
fn a_folder_that_refuses_removal_does_not_stop_the_rest() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);
    fs.set_nonempty_dir(PathBuf::from("C:\\proj\\img\\a"));

    let res = run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the move itself should succeed even when a folder that is not empty is mixed in");

    assert_eq!(
        removed(&fs),
        vec![
            PathBuf::from("C:\\proj\\img\\a\\b"),
            PathBuf::from("C:\\proj\\img\\a"),
            PathBuf::from("C:\\proj\\img"),
        ],
        "both before and after the refused folder must be tried"
    );
}

/// A folder whose enumeration failed is not put on the list of opened folders = it is not made a
/// cleanup target.
///
/// There may be children that the enumeration did not return, so attempting a deletion would tip
/// toward losing more.
///
/// Fails when: a folder whose enumeration failed is also made a cleanup target.
#[test]
fn a_subtree_that_could_not_be_listed_is_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true), ("ok", true)]);
    // `img\a` is made to fail enumeration (no `put_dir` = `list_directory` returns
    // `PathNotFound`. The same setup as the existing test
    // `a_subtree_that_cannot_be_listed_is_reported_and_its_siblings_still_move`).
    fs.set_error(PathBuf::from("C:\\proj\\img\\a"), "boom".to_string());
    put_dir(&fs, "C:\\proj\\img\\ok", &[("z.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the move should succeed even with a branch that cannot be enumerated");

    let removed = removed(&fs);
    assert!(
        !removed.contains(&PathBuf::from("C:\\proj\\img\\a")),
        "a folder whose enumeration failed is not made a cleanup target: {removed:?}"
    );
    assert!(removed.contains(&PathBuf::from("C:\\proj\\img\\ok")));
    assert!(removed.contains(&PathBuf::from("C:\\proj\\img")));
}

/// If the marked folder itself (the origin) is a reparse point, the files under it are carried but
/// no cleanup is done — `remove_dir` deletes a junction even when its target is not empty.
///
/// Fails when: the origin is made a cleanup target without looking at the reparse point judgment.
#[test]
fn a_reparse_point_marked_folder_is_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\link", &[("x.png", false)]);

    run_job(move_job(
        vec![marked_dir("C:\\proj\\link", "", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\link\\x.png")],
            PathBuf::from("D:\\out"),
        )],
        "the files under it are carried"
    );
    assert!(
        removed(&fs).is_empty(),
        "if the origin is a reparse point, no cleanup is done: {:?}",
        removed(&fs)
    );
}

/// A move that the user aborted does not clean up the opened source folders — it does not add
/// needless round trips to the cloud.
///
/// Fails when: the cleanup is called even for an aborted result.
#[test]
fn a_cancelled_move_leaves_the_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\img", &[("a", true)]);
    put_dir(&fs, "C:\\proj\\img\\a", &[("x.png", false), ("b", true)]);
    put_dir(&fs, "C:\\proj\\img\\a\\b", &[("y.png", false)]);

    let (res, _) = run_job_watching(
        move_job(vec![marked_dir("C:\\proj\\img", "", &fs_dyn)], &fs_dyn),
        &|_| {},
        true,
    );

    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "it returns as aborted: {res:?}"
    );
    assert!(
        removed(&fs).is_empty(),
        "an aborted move does no cleanup: {:?}",
        removed(&fs)
    );
}

// ---- Lift (#1439): the direct children go up one level as they are ----

/// **The core of this Issue.** A lift makes each direct child (both files and folders) one item
/// as it is, and carries it to the parent. Unlike a flatten copy, which descends every level
/// under it, the subfolder `inner` is itself one item, and the `c.txt` inside is not expanded.
/// Names are not folded either (`dest_name` is all `None`).
///
/// Fails when: it descends under `inner` and makes `c.txt` a standalone item / the names are
/// folded.
#[test]
fn lift_moves_the_direct_children_as_whole_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("inner", true)]);
    put_dir(&fs, "C:\\p\\sub\\inner", &[("c.txt", false)]);

    run_job(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\p\\sub\\a.txt"),
                PathBuf::from("C:\\p\\sub\\inner"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "the direct children must be passed one by one as they are (without descending under inner)"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![None, None]],
        "a lift does not fold names"
    );
}

/// The position at the source of a lifted item is **the real name of the container** (the same
/// derivation as #2030 / #2033). The Undo of a move uses it as the restore destination.
///
/// Fails when: the placement is not pushed / `dest_name` is attached.
#[test]
fn lift_records_the_container_as_the_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    let info = run_job_undo(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));

    assert_eq!(
        origin_of_src(&info, "C:\\p\\sub\\a.txt"),
        Some((vec!["sub".to_string()], "a.txt".to_string()))
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\p\\sub\\a.txt"))
            .and_then(|p| p.dest_name.clone()),
        None,
        "a lift does not fold names"
    );
    assert_eq!(
        info.descended_placements
            .get(Path::new("C:\\p\\sub\\a.txt"))
            .map(|p| p.top_src.clone()),
        Some(PathBuf::from("C:\\p\\sub")),
        "the boundary path of the top-level item that was submitted, for the tag follow-up (#1319) to tie to the table at submission time"
    );
}

/// After a move has finished carrying, the container opened by the lift (the [`OpenedSource`] at
/// depth 0) is deleted (#2029).
///
/// Fails when: the container is not made a cleanup target / it goes on to delete the children
/// (including folders) too.
#[test]
fn lift_removes_the_emptied_container_after_the_move() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    run_job(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("the move should succeed");

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\p\\sub")],
        "only the container must be deleted, once"
    );
}

/// Looks up the results' `removed_sources` as a sequence of `(path, top_src, sub_dirs)` (#2784).
fn removed_sources_of(
    info: &crate::application::job_manager::TransferUndoInfo,
) -> Vec<(PathBuf, PathBuf, Vec<String>)> {
    info.removed_sources
        .iter()
        .map(|r| (r.path.clone(), r.top_src.clone(), r.sub_dirs.clone()))
        .collect()
}

/// The sequence of `top_name` of the results' `removed_sources` (#2784).
fn removed_top_names_of(info: &crate::application::job_manager::TransferUndoInfo) -> Vec<String> {
    info.removed_sources
        .iter()
        .map(|r| r.top_name.clone())
        .collect()
}

/// A move that folds the hierarchy puts the source folders it actually deleted into the results,
/// together with the top-level item and the sequence of real names from the origin (the reader is
/// the tag follow-up, #2784).
///
/// Fails when: the deleted folders are not carried in the results / `top_src` or `sub_dirs` are
/// wrong.
#[test]
fn flatten_move_reports_removed_source_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        removed_sources_of(&info),
        vec![
            (
                PathBuf::from("C:\\p\\sub\\S"),
                PathBuf::from("C:\\p\\sub"),
                vec!["S".to_string()],
            ),
            (
                PathBuf::from("C:\\p\\sub"),
                PathBuf::from("C:\\p\\sub"),
                Vec::new(),
            ),
        ],
        "only the deleted folders must be carried, in order from the deepest"
    );
    assert_eq!(
        removed_top_names_of(&info),
        vec!["sub".to_string(), "sub".to_string()],
        "the real name of the origin must be carried for folders of every depth (the material for building the hierarchy of Undo's restore destination)"
    );
}

/// A folder that could not be deleted (not empty) is not carried in the results.
///
/// Fails when: even a folder that was merely tried and not deleted is carried.
#[test]
fn removed_sources_omits_folders_that_were_not_removed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);
    fs.set_nonempty_dir(PathBuf::from("C:\\p\\sub\\S"));

    let info = run_job_undo(move_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\p\\sub\\S"), PathBuf::from("C:\\p\\sub")],
        "both must be tried (precondition)"
    );
    assert_eq!(
        removed_sources_of(&info),
        vec![(
            PathBuf::from("C:\\p\\sub"),
            PathBuf::from("C:\\p\\sub"),
            Vec::new(),
        )],
        "the refused `S` is not carried"
    );
}

/// A copy does not delete the source, so the results for deleted folders are empty.
///
/// Fails when: `removed_sources` is filled in even for a copy.
#[test]
fn flatten_copy_reports_no_removed_sources() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("S", true)]);
    put_dir(&fs, "C:\\p\\sub\\S", &[("b.txt", false)]);

    let info = run_job_undo(copy_job(
        vec![marked_dir("C:\\p\\sub", "", &fs_dyn)],
        &fs_dyn,
    ));

    assert!(
        info.removed_sources.is_empty(),
        "a copy does not delete the source: {:?}",
        info.removed_sources
    );
}

/// The container (origin) deleted by a lift's move is carried in the results. `sub_dirs` is empty.
///
/// Fails when: `top_src` / `sub_dirs` of `OpenedSource` are built wrongly on the lift route / the
/// container is not carried in the results.
#[test]
fn lift_reports_the_removed_container() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    let info = run_job_undo(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));

    assert_eq!(
        removed_sources_of(&info),
        vec![(
            PathBuf::from("C:\\p\\sub"),
            PathBuf::from("C:\\p\\sub"),
            Vec::new(),
        )],
        "the container must be carried"
    );
    assert_eq!(
        removed_top_names_of(&info),
        vec!["sub".to_string()],
        "the real name of the origin must be carried on the lift route too"
    );
}

/// In a copy the source correctly remains, so the cleanup of the container opened by the lift is
/// never called.
///
/// Fails when: `remove_emptied_sources` is also called from `CopyJob::execute`.
#[test]
fn lift_copy_leaves_the_container() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false)]);

    run_job(copy_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn))
        .expect("the copy should succeed");

    assert!(
        removed(&fs).is_empty(),
        "a copy does not go and delete the container: {:?}",
        removed(&fs)
    );
}

/// A child with the same name as the container (including differences in case, by the default
/// [`NameEquivalence::IgnoreCase`]) would collide with the container itself at the place lifted to
/// (the parent), so it is not carried — it is left on the list as "skipped".
///
/// Fails when: the same-named child is carried as is (it collides with the container itself at
/// the parent) / it is not put on the list.
#[test]
fn lift_skips_a_child_that_shares_the_containers_name() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("SUB", true), ("x.txt", false)]);

    let (res, unfinished) =
        run_job_unfinished(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));
    res.expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![PathBuf::from("C:\\p\\sub\\x.txt")],
            PathBuf::from("D:\\out"),
        )],
        "a child with the same name as the container is not carried"
    );
    let skipped = unfinished
        .iter()
        .find(|u| u.src == Path::new("C:\\p\\sub\\SUB"))
        .expect("the same-named child should remain on the list");
    assert_eq!(skipped.kind, UnfinishedKind::Skipped);
    assert_eq!(
        skipped.top_src,
        PathBuf::from("C:\\p\\sub"),
        "it must point to the top level at submission time (the container)"
    );
}

/// The snapshot of the list can become stale. If, as a result of re-fetching the entity, **it is
/// not a folder**, it is not turned into a self-transfer that tries to move itself to the parent
/// (= its own location); it is not carried and is left on the list.
///
/// Fails when: it is passed through as is and a self-transfer is attempted (the "non-directory
/// passes through" of [`Descend::Flatten`] is reused).
#[test]
fn lift_reports_a_stale_non_folder_instead_of_moving_it_onto_itself() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // Not marked as a directory = get_item returns a file.
    fs.set_read_data(PathBuf::from("C:\\p\\notdir"), b"x".to_vec());

    let (res, report) = run_job_report(move_job(
        vec![lifted_dir("C:\\p\\notdir", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even when there is nothing else to carry");

    assert!(
        moved(&fs).is_empty(),
        "an item that is not a folder is being carried: {:?}",
        moved(&fs)
    );
    assert_eq!(
        report,
        vec![(PathBuf::from("C:\\p\\notdir"), UnfinishedKind::Skipped)]
    );
}

/// If the enumeration of the container itself fails, nothing is carried and no cleanup (deleting
/// the container) is attempted either.
///
/// Fails when: the whole job is dropped on an enumeration failure / the cleanup is attempted.
#[test]
fn lift_leaves_a_container_whose_listing_failed() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // That it exists as a directory is known from `get_item`, but the enumeration target is not
    // registered, so `list_directory` fails with `PathNotFound`.
    fs.mark_as_dir(PathBuf::from("C:\\p\\sub"));

    let (res, report) = run_job_report(move_job(vec![lifted_dir("C:\\p\\sub", &fs_dyn)], &fs_dyn));
    res.expect("the job should succeed if there is nothing else to carry even though the enumeration failed");

    assert!(moved(&fs).is_empty());
    assert!(
        removed(&fs).is_empty(),
        "a container whose enumeration failed is not made a cleanup target: {:?}",
        removed(&fs)
    );
    let (src, kind) = report
        .first()
        .expect("the list is empty (the enumeration failure has vanished)")
        .clone();
    assert_eq!(src, PathBuf::from("C:\\p\\sub"));
    assert!(
        matches!(kind, UnfinishedKind::Failed { .. }),
        "a container that could not be enumerated is \"meant to be carried but could not be\": {kind:?}"
    );
}

// ---- Range specification by a held filter (#2229) ----

/// **The core of this Issue.** Even in an ordinary copy with no `descend` instruction, if a mask
/// is attached, folders are always followed and only the matching files are carried. The
/// hierarchy is kept (unlike a flatten copy, names are not folded).
///
/// Fails when: the mask is ignored and everything is carried / the matching is removed and
/// non-matching files are carried too / the hierarchy is folded (worked into the name).
#[test]
fn masked_folder_keeps_hierarchy_with_matching_files_only() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\a",
        &[("x.jpg", false), ("y.txt", false), ("sub", true)],
    );
    put_dir(&fs, "C:\\proj\\a\\sub", &[("z.jpg", false)]);

    run_job(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    let mut groups = copied(&fs);
    groups.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        groups,
        vec![
            (
                vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
                PathBuf::from("D:\\out\\a"),
            ),
            (
                vec![PathBuf::from("C:\\proj\\a\\sub\\z.jpg")],
                PathBuf::from("D:\\out\\a\\sub"),
            ),
        ],
        "y.txt is not carried, and the hierarchy is reproduced at the destination as is"
    );
}

/// A folder with no matching file at all (originally empty, or a branch with zero matches) does
/// not get an empty container created at the destination (zero items). It is not made an error
/// either.
///
/// Fails when: a container is created even for a branch with zero matches / the expansion returns
/// `Err`.
#[test]
fn masked_folder_does_not_create_folders_without_matches() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("empty", true), ("other", true)]);
    put_dir(&fs, "C:\\proj\\a\\empty", &[]);
    put_dir(&fs, "C:\\proj\\a\\other", &[("w.txt", false)]);

    let res = run_job(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even with zero matches");

    assert!(
        copied(&fs).is_empty(),
        "nothing matches, so nothing is transferred: {:?}",
        copied(&fs)
    );
}

/// The cleanup of a move (#2029) deletes **only the folders from which files were actually
/// carried out**. A branch that was empty from the start, or one that remained empty with zero
/// matches, is not deleted — a place the user deliberately excluded with the mask must not be
/// deleted by the cleanup just because it happened to be empty.
///
/// Fails when: it deletes unconditionally, as a descent aggregation without a mask does (even
/// `empty` / `other` are deleted).
#[test]
fn masked_move_removes_only_folders_it_emptied() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\a",
        &[("x.jpg", false), ("empty", true), ("other", true)],
    );
    put_dir(&fs, "C:\\proj\\a\\empty", &[]);
    put_dir(&fs, "C:\\proj\\a\\other", &[("w.txt", false)]);

    run_job(move_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the move should succeed");

    assert_eq!(
        removed(&fs),
        vec![PathBuf::from("C:\\proj\\a")],
        "only the folders from which matching files were carried out are deleted (empty / other are kept)"
    );
}

/// The placement of children narrowed by the mask pushes the real position at the source, under
/// the same convention as a normal descent (#2033). The place Undo restores to is this `origin`.
///
/// Fails when: the placement is not pushed / `origin` is made underivable (an ordinary masked
/// transfer that is not an alias copy would have its whole Undo fall to irreversible).
#[test]
fn masked_placements_carry_origin_for_undo() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("sub", true)]);
    put_dir(&fs, "C:\\proj\\a\\sub", &[("z.jpg", false)]);

    let info = run_job_undo(move_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\proj\\a\\sub\\z.jpg"),
        Some((
            vec!["a".to_string(), "sub".to_string()],
            "z.jpg".to_string()
        )),
        "the position at the source is a sequence of real-name hierarchy levels"
    );
}

/// When a mask is attached to [`Descend::Flatten`] (flatten copy / flatten move), the files are
/// narrowed while the names stay folded.
///
/// Fails when: the mask is ignored and `y.txt` is also folded and carried.
#[test]
fn flatten_with_mask_skips_non_matching() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("x.jpg", false), ("y.txt", false)]);

    run_job(copy_job(
        vec![masked_flatten_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
            PathBuf::from("D:\\out"),
        )],
        "y.txt is neither folded nor carried"
    );
    assert_eq!(dest_names(&fs), vec![vec![Some("a_x.jpg".to_string())]]);
}

/// Even if the mask is attached to the file itself, it does not narrow — an item the user
/// explicitly chose is carried as is even if its name does not match the mask.
///
/// Fails when: the matching is applied to a top-level file too and it is dropped.
#[test]
fn mask_on_a_top_level_file_passes_it_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\note.txt"), b"x".to_vec());

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\note.txt")],
        vec!["note.txt".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(copy_job(vec![item], &fs_dyn)).expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\note.txt")],
            PathBuf::from("D:\\out"),
        )],
        "even a name that does not match the mask, the chosen file itself is carried"
    );
}

/// [`Descend::Lift`] (lift) ignores the mask (#2229 M1). The direct children are all carried
/// regardless of matching.
///
/// Fails when: non-matching children are dropped in a lift too.
#[test]
fn lift_ignores_mask() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\sub", &[("a.txt", false), ("b.jpg", false)]);

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\p\\sub")],
        vec!["sub".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_descend(Some(Descend::Lift))
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(move_job(vec![item], &fs_dyn)).expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\p\\sub\\a.txt"),
                PathBuf::from("C:\\p\\sub\\b.jpg"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "all direct children are carried regardless of the mask"
    );
}

/// Even in an alias copy / move (the top `dest_name` is an alias), the destination hierarchy of
/// what is narrowed by the mask under it is based on **that alias** — it is placed under `b`,
/// which the user named, not under the source's real name `a`.
///
/// Fails when: the source's real name is used at the head of the destination hierarchy (the alias
/// the user specified is not reflected).
#[test]
fn masked_rel_dir_follows_the_renamed_top() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("x.jpg", false)]);

    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\a")],
        vec!["a".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_new_name("b")
    .expect("`b` is a name that can be generated")
    .with_subtree(Some(SubtreeFilter::Include("*.jpg".to_string())));

    run_job(copy_job(vec![item], &fs_dyn)).expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![PathBuf::from("C:\\proj\\a\\x.jpg")],
            PathBuf::from("D:\\out\\b"),
        )],
        "the destination hierarchy is cut under the alias `b`"
    );
}

/// If the enumeration of the masked top-level folder **itself** fails, the row in the list has no
/// prefix (the origin itself could not be descended, so no subfolder has been cut yet).
///
/// A retry (`retry_sources`) resubmits this row as `owner.rel_dir + item.rel_dir` with the mask
/// attached, and `expand_masked` pushes `[base]` again. If `[base]` were given here, the
/// container's name would be pushed twice onto the destination hierarchy at every retry.
///
/// Fails when: `[base]` is pushed onto `rel_dir` even for an enumeration failure of the origin
/// itself.
#[test]
fn masked_root_listing_failure_is_recorded_without_a_prefix() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.mark_as_dir(PathBuf::from("C:\\proj\\a"));
    // Make only the enumeration fail (`get_item` succeeds via `mark_as_dir`).
    fs.set_error(PathBuf::from("C:\\proj\\a"), "boom".to_string());

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even when there is nothing else to carry");

    let item = unfinished
        .first()
        .expect("the list is empty (the enumeration failure has vanished)");
    assert_eq!(item.src, PathBuf::from("C:\\proj\\a"));
    assert!(
        matches!(item.kind, UnfinishedKind::Failed { .. }),
        "an origin that could not be enumerated is \"meant to be carried but could not be\": {:?}",
        item.kind
    );
    assert_eq!(
        item.rel_dir,
        Vec::<String>::new(),
        "an enumeration failure of the origin itself has no prefix (to prevent a retry from pushing twice)"
    );
}

/// If the enumeration of a **subfolder** under the masked top-level folder fails, the row in the
/// list has "up to the container's name" as its prefix (the same convention as
/// [`a_skipped_row_carries_the_folded_prefix_of_its_branch`]).
///
/// Fails when: there is no prefix even for the enumeration failure of a subfolder (it is treated
/// the same as the origin itself).
#[test]
fn masked_sub_listing_failure_is_recorded_under_the_top() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("sub", true)]);
    // `sub` appears in the enumeration result as a directory, but its content is not registered
    // (= `list_directory` fails with `PathNotFound`).

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed even when there is nothing else to carry");

    let item = unfinished
        .first()
        .expect("the list is empty (the enumeration failure has vanished)");
    assert_eq!(item.src, PathBuf::from("C:\\proj\\a\\sub"));
    assert!(
        matches!(item.kind, UnfinishedKind::Failed { .. }),
        "a subfolder that could not be enumerated is \"meant to be carried but could not be\": {:?}",
        item.kind
    );
    assert_eq!(
        item.rel_dir,
        vec!["a".to_string()],
        "an enumeration failure of a subfolder has the container's name as its prefix"
    );
}

// ---- Scan for conditional deletion (#2240) ----

/// Calls `collect_masked_files` directly (progress is discarded, no cancellation).
fn collect_masked(
    items: Vec<TransferSource>,
) -> (Result<Vec<TransferSource>, AppError>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(false);
    let mut unfinished = Vec::new();
    let res = super::super::flatten_descend::collect_masked_files(
        &items,
        &|_| {},
        &cancel,
        &mut unfinished,
        &crate::infrastructure::item_metadata::MetadataResolver,
    );
    (res, unfinished)
}

/// A masked folder is expanded into the matching files, and the folder itself and the non-matching
/// files do not remain in the result. A directly selected file without a mask passes through as
/// is.
///
/// Fails when: a non-matching file or the folder itself gets mixed into the result.
#[test]
fn collect_masked_files_returns_only_matching_files_and_no_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\top",
        &[
            ("a.log", false),
            ("b.txt", false),
            ("sub", true),
            ("empty", true),
        ],
    );
    put_dir(
        &fs,
        "C:\\proj\\top\\sub",
        &[("c.log", false), ("d.txt", false)],
    );
    put_dir(&fs, "C:\\proj\\top\\empty", &[]);
    fs.set_read_data(PathBuf::from("C:\\proj\\direct.log"), b"x".to_vec());

    let direct = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\direct.log")],
        vec!["direct.log".to_string()],
        &fs_dyn,
    )
    .remove(0);

    let (res, unfinished) =
        collect_masked(vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn), direct]);
    let files = res.expect("the scan should succeed");
    assert!(
        unfinished.is_empty(),
        "all enumerations should succeed: {unfinished:?}"
    );

    let mut names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "a.log".to_string(),
            "c.log".to_string(),
            "direct.log".to_string()
        ],
        "only the matching files and the directly selected files must remain (folders and non-matching ones are not included)"
    );

    let c_log = files
        .iter()
        .find(|f| f.name == "c.log")
        .expect("the matching file under sub is not in the result");
    assert_eq!(
        c_log.rel_dir,
        vec!["top".to_string(), "sub".to_string()],
        "rel_dir is item.rel_dir + [base] + sub_dirs"
    );
}

/// A folder under it whose enumeration failed is put in `unfinished`, and the other matching files
/// are returned.
///
/// Fails when: the enumeration failure is swallowed / the whole scan is given up on a failure.
#[test]
fn collect_masked_files_counts_unreadable_folders() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false), ("broken", true)]);
    // `broken` appears in the enumeration result as a directory, but its content is not
    // registered (= `list_directory` fails with `PathNotFound`).

    let (res, unfinished) = collect_masked(vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)]);
    let files =
        res.expect("the scan should succeed (an enumeration failure is recorded, not swallowed)");

    assert_eq!(
        files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
        vec!["a.log".to_string()],
        "the matching file that could be read is returned"
    );
    assert_eq!(
        unfinished.len(),
        1,
        "the folder that could not be enumerated is recorded: {unfinished:?}"
    );
    assert_eq!(unfinished[0].src, PathBuf::from("C:\\proj\\top\\broken"));
}

/// If the origin (the chosen folder) is a junction / symbolic link, the deletion scan does not
/// descend and puts it in `unfinished` as Skipped — a transfer descends into the origin's link
/// only once, but doing that for a deletion would send the real files at the link target to the
/// Recycle Bin (a normal deletion deletes only the link itself).
///
/// Fails when: the expansion is done without looking at the origin's reparse point judgment.
#[test]
fn collect_masked_files_does_not_descend_into_a_reparse_origin() {
    let fs = Arc::new(MockFileSystem::new(vec![]).item_attributes(REPARSE));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\link", &[("x.log", false)]);

    let (res, unfinished) = collect_masked(vec![masked_dir("C:\\proj\\link", "*.log", &fs_dyn)]);
    let files = res.expect("the scan should succeed");

    assert!(
        files.is_empty(),
        "the files at the link target are not made targets: {files:?}"
    );
    assert_eq!(unfinished.len(), 1, "{unfinished:?}");
    assert_eq!(unfinished[0].src, PathBuf::from("C:\\proj\\link"));
    assert!(matches!(unfinished[0].kind, UnfinishedKind::Skipped));
}

/// Runs `FilteredDeleteScanJob::execute` with a minimal `JobContext`.
fn run_filtered_delete_scan(job: &FilteredDeleteScanJob, cancelled: bool) -> Result<(), AppError> {
    let cancel = AtomicBool::new(cancelled);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    job.execute(&ctx)
}

/// Run with an already-canceled token, it returns `Err(OperationCancelled)`, and `collected` is
/// not written and stays at the default.
///
/// Fails when: a partial result is written to `collected` even on cancellation (the confirmation
/// dialog would show a count while overlooking the branches not yet scanned).
#[test]
fn filtered_delete_scan_job_writes_nothing_when_cancelled() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false)]);

    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    let job = FilteredDeleteScanJob {
        items: vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)],
        collected: collected.clone(),
    };

    let res = run_filtered_delete_scan(&job, true);
    assert!(
        matches!(res, Err(AppError::OperationCancelled)),
        "it returns as aborted: {res:?}"
    );
    let scan = collected.lock().unwrap();
    assert!(
        scan.files.is_empty(),
        "no result is written on cancellation: {:?}",
        scan.files
    );
    assert_eq!(scan.unfinished_count, 0);
}

/// On success, the file list and `unfinished_count` are written to `collected`.
///
/// Fails when: `collected` is not updated even on success / the counts disagree.
#[test]
fn filtered_delete_scan_job_records_files_and_unfinished_count() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\top", &[("a.log", false), ("broken", true)]);

    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    let job = FilteredDeleteScanJob {
        items: vec![masked_dir("C:\\proj\\top", "*.log", &fs_dyn)],
        collected: collected.clone(),
    };

    run_filtered_delete_scan(&job, false).expect("the scan should succeed");

    let scan = collected.lock().unwrap();
    assert_eq!(
        scan.files
            .iter()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>(),
        vec!["a.log".to_string()],
        "the matching files are written"
    );
    assert_eq!(
        scan.unfinished_count, 1,
        "the number of folders that could not be enumerated is written"
    );
}

// ---- Exclusion patterns (#1406) ----

/// One folder with an exclusion pattern (no `descend` attached. The form of an ordinary copy /
/// move).
fn excluded_dir(path: &str, patterns: &str, fs: &Arc<dyn FileSystem>) -> TransferSource {
    let name = leaf(path);
    let patterns = crate::domain::exclude_patterns::ExcludePatterns::parse(patterns)
        .expect("a readable pattern")
        .expect("a non-empty pattern");
    TransferSource::all_from(vec![PathBuf::from(path)], vec![name], fs)
        .remove(0)
        .with_subtree(Some(SubtreeFilter::Exclude(patterns)))
}

/// The folders created at the destination (`(parent, name)`).
fn created_dirs(fs: &MockFileSystem) -> Vec<(PathBuf, String)> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(parent, name) => Some((parent.clone(), name.clone())),
            _ => None,
        })
        .collect()
}

/// Lines up the source paths that were carried flat (the boundaries between calls are not looked
/// at).
fn copied_srcs(fs: &MockFileSystem) -> Vec<PathBuf> {
    let mut srcs: Vec<PathBuf> = copied(fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    srcs
}

/// Typical form: `src/{a.txt, b.tmp, empty/, node_modules/x.js, sub/c.tmp, keep/d.txt}`.
fn put_typical_tree(fs: &MockFileSystem) {
    put_dir(
        fs,
        "C:\\p\\src",
        &[
            ("a.txt", false),
            ("b.tmp", false),
            ("empty", true),
            ("node_modules", true),
            ("sub", true),
            ("keep", true),
        ],
    );
    put_dir(fs, "C:\\p\\src\\empty", &[]);
    put_dir(fs, "C:\\p\\src\\node_modules", &[("x.js", false)]);
    put_dir(fs, "C:\\p\\src\\sub", &[("c.tmp", false)]);
    put_dir(fs, "C:\\p\\src\\keep", &[("d.txt", false)]);
}

/// It does not descend into a folder that matches an exclusion (it does not even enumerate it).
///
/// Fails when: excluded folders are also followed and their content is discarded afterwards
/// (enumerating the whole huge tree of `node_modules`).
#[test]
fn excluded_dir_is_not_descended() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the job should succeed");

    assert!(
        !listed(&fs).contains(&PathBuf::from("C:\\p\\src\\node_modules")),
        "an excluded folder was enumerated: {:?}",
        listed(&fs)
    );
    let srcs = copied_srcs(&fs);
    for gone in [
        "C:\\p\\src\\b.tmp",
        "C:\\p\\src\\node_modules",
        "C:\\p\\src\\sub\\c.tmp",
    ] {
        assert!(
            !srcs.contains(&PathBuf::from(gone)),
            "{gone} should be excluded: {srcs:?}"
        );
    }
}

/// A branch that contains nothing matching an exclusion is carried as one item, still as a folder
/// (an empty folder remains too).
///
/// Fails when: everything is broken down into files (`keep` becomes `keep\d.txt`, and the empty
/// `empty` vanishes).
#[test]
fn untainted_subtree_stays_one_item() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the job should succeed");

    assert_eq!(
        copied_srcs(&fs),
        vec![
            PathBuf::from("C:\\p\\src\\a.txt"),
            PathBuf::from("C:\\p\\src\\empty"),
            PathBuf::from("C:\\p\\src\\keep"),
        ],
        "a branch that is not tainted is one folder item, and the tainted `sub` has only excluded things"
    );
    // The items directly under the origin go to the destination `D:\out\src` (the hierarchy is
    // kept).
    for (_, dest) in copied(&fs) {
        assert_eq!(dest, PathBuf::from("D:\\out\\src"));
    }
}

/// A folder whose content was entirely excluded is also created empty at the destination ("a
/// copy lacking only the excluded part").
///
/// Fails when: a folder with no items to carry vanishes together with its container (no
/// `ensure_dirs` is made).
#[test]
fn emptied_dir_is_ensured() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the job should succeed");

    let created = created_dirs(&fs);
    assert!(
        created.contains(&(PathBuf::from("D:\\out\\src"), "sub".to_string())),
        "`sub`, whose content was entirely excluded, should be created at the destination: {created:?}"
    );
    assert!(
        !created.iter().any(|(_, name)| name == "node_modules"),
        "an excluded folder is not created: {created:?}"
    );
}

/// If no exclusion matches at all, the origin stays as one folder item without narrowing (the
/// same form as a conventional transfer).
///
/// Fails when: it is broken down even if nothing matches / it is passed along with the narrowing
/// still attached and expanded twice.
#[test]
fn nothing_excluded_keeps_the_folder_whole() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\p\\src", &[("a.txt", false), ("keep", true)]);
    put_dir(&fs, "C:\\p\\src\\keep", &[("d.txt", false)]);

    run_job(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the job should succeed");

    assert_eq!(
        copied(&fs),
        vec![(vec![PathBuf::from("C:\\p\\src")], PathBuf::from("D:\\out"))]
    );
    assert!(
        created_dirs(&fs).is_empty(),
        "no container is created separately"
    );
}

/// A move leaves the excluded things at the source, and the cleanup (#2029) does not go and
/// delete the source folders.
///
/// Fails when: the folders descended into are pushed onto `opened` (an attempt to delete them
/// together with the excluded things runs).
#[test]
fn excluded_move_pushes_no_opened() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);

    run_job(move_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ))
    .expect("the job should succeed");

    let mut srcs: Vec<PathBuf> = moved(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(
        srcs,
        vec![
            PathBuf::from("C:\\p\\src\\a.txt"),
            PathBuf::from("C:\\p\\src\\empty"),
            PathBuf::from("C:\\p\\src\\keep"),
        ]
    );
    assert!(
        removed(&fs).is_empty(),
        "the cleanup is not called: {:?}",
        removed(&fs)
    );
}

/// For the items carried (both files and branches carried still as folders), the position at the
/// source is pushed (for Undo).
///
/// Fails when: the placement of a branch carried still as a folder is missing (the Undo of a move
/// tips over to irreversible).
#[test]
fn excluded_placements_cover_dir_items() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_typical_tree(&fs);
    put_dir(&fs, "C:\\p\\src\\sub", &[("c.tmp", false), ("inner", true)]);
    put_dir(&fs, "C:\\p\\src\\sub\\inner", &[("e.txt", false)]);

    let info = run_job_undo(move_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp;node_modules/", &fs_dyn)],
        &fs_dyn,
    ));

    assert_eq!(
        origin_of_src(&info, "C:\\p\\src\\keep"),
        Some((vec!["src".to_string()], "keep".to_string()))
    );
    assert_eq!(
        origin_of_src(&info, "C:\\p\\src\\sub\\inner"),
        Some((
            vec!["src".to_string(), "sub".to_string()],
            "inner".to_string()
        ))
    );
}

/// A branch whose enumeration failed is not carried and is put on the list (its inside cannot be
/// read, so the exclusion cannot be guaranteed).
///
/// Fails when: a branch that could not be read is carried still as a folder (excluded things
/// could be carried through).
#[test]
fn excluded_listing_failure_is_reported_not_carried() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    // `locked` appears in the listing but its content is not registered (= `list_directory`
    // fails).
    put_dir(&fs, "C:\\p\\src", &[("a.txt", false), ("locked", true)]);

    let (res, unfinished) = run_job_unfinished(copy_job(
        vec![excluded_dir("C:\\p\\src", "*.tmp", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the job should succeed");

    assert_eq!(copied_srcs(&fs), vec![PathBuf::from("C:\\p\\src\\a.txt")]);
    let row = unfinished
        .iter()
        .find(|u| u.src == Path::new("C:\\p\\src\\locked"))
        .expect("a branch that could not be read is put on the list");
    assert_eq!(row.rel_dir, vec!["src".to_string()]);
}

// ---- Reparse tags whose content can be read transparently (deduplication, etc.; #2402) ----

/// Sets up only files directly under `dir` as `(name, reparse tag)`. The attributes are
/// `REPARSE | ARCHIVE` (the tag is synthesized, so that it is carried is confirmed with the mock
/// — reading it on a real FS fails with 1920).
fn put_dir_tagged_files(mock: &MockFileSystem, dir: &str, files: &[(&str, u32)]) {
    let dir = PathBuf::from(dir);
    mock.mark_as_dir(dir.clone());
    let items = files
        .iter()
        .map(|(name, tag)| {
            let path = dir.join(name);
            mock.set_read_data(path.clone(), b"x".to_vec());
            FileItem::new(
                (*name).to_string(),
                path,
                FileType::File,
                1,
                None,
                REPARSE | 0x20,
            )
            .with_reparse_tag(*tag)
        })
        .collect();
    mock.set_directory_listing(dir, items);
}

const DEDUP_TAG: u32 = 0x8000_0013;
const AF_UNIX_TAG: u32 = 0x8000_0023;

/// The expansion of a descent aggregation (flatten copy) puts deduplicated children among the
/// items to carry and does not put them in unfinished. A child with an unreadable tag (AF_UNIX) is
/// put on as Skipped, as before.
///
/// Fails when: the judgment of the children of the descent aggregation is reverted to
/// `is_reparse_point()`.
#[test]
fn the_flatten_descent_carries_a_dedup_child() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_tagged_files(
        &fs,
        "C:\\proj\\img",
        &[("dedup.bin", DEDUP_TAG), ("sock", AF_UNIX_TAG)],
    );

    let (res, report) = run_job_report(copy_job(
        vec![marked_dir("C:\\proj\\img", "", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the copy should succeed");

    let mut srcs: Vec<PathBuf> = copied(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(srcs, vec![PathBuf::from("C:\\proj\\img\\dedup.bin")]);
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\img\\sock"),
            UnfinishedKind::Skipped
        )],
        "only the child with an unreadable tag goes into unfinished"
    );
}

/// The expansion of a held filter also puts deduplicated children among the items to carry and
/// does not put them in unfinished.
///
/// Fails when: the judgment of the children of the held filter expansion is reverted to
/// `is_reparse_point()`.
#[test]
fn the_masked_expansion_carries_a_dedup_child() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir_tagged_files(
        &fs,
        "C:\\proj\\a",
        &[("dedup.bin", DEDUP_TAG), ("sock.bin", AF_UNIX_TAG)],
    );

    let (res, report) = run_job_report(copy_job(
        vec![masked_dir("C:\\proj\\a", "*.bin", &fs_dyn)],
        &fs_dyn,
    ));
    res.expect("the copy should succeed");

    let mut srcs: Vec<PathBuf> = copied(&fs).into_iter().flat_map(|(s, _)| s).collect();
    srcs.sort();
    assert_eq!(srcs, vec![PathBuf::from("C:\\proj\\a\\dedup.bin")]);
    assert_eq!(
        report,
        vec![(
            PathBuf::from("C:\\proj\\a\\sock.bin"),
            UnfinishedKind::Skipped
        )],
        "only the child with an unreadable tag goes into unfinished"
    );
}

// ---- Metadata conditions of a mask (#2577) ----

/// A resolver that looks up a path → width table (a path not in the table has no value).
struct WidthResolver(Vec<(PathBuf, u32)>);

impl crate::application::roles_updater::RoleResolver for WidthResolver {
    fn resolve(
        &self,
        item: &crate::application::roles_updater::RoleItem,
        _kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
        let meta = self.0.iter().find(|(p, _)| *p == item.path).map(|(_, w)| {
            Arc::new(crate::domain::item_metadata::ItemMetadata {
                width: Some(*w),
                ..Default::default()
            })
        });
        Ok(crate::application::roles_updater::RoleValue::Metadata(meta))
    }
}

fn widths(table: &[(&str, u32)]) -> WidthResolver {
    WidthResolver(table.iter().map(|(p, w)| (PathBuf::from(p), *w)).collect())
}

/// Calls `expand_descended` directly with a fake resolver (progress is discarded, no
/// cancellation). Returns the source paths of the items after expansion (sorted) and
/// `unfinished`.
fn expand_with(
    items: Vec<TransferSource>,
    resolver: &dyn crate::application::roles_updater::RoleResolver,
) -> (Vec<PathBuf>, Vec<UnfinishedItem>) {
    let cancel = AtomicBool::new(false);
    let mut unfinished = crate::application::job_manager::UnfinishedRows::new();
    let expansion = super::super::flatten_descend::expand_descended(
        &items,
        &|_| {},
        &cancel,
        &mut unfinished,
        resolver,
        None,
    )
    .expect("the expansion should succeed");
    let mut paths: Vec<PathBuf> = expansion.items.iter().map(|i| i.path.clone()).collect();
    paths.sort();
    (paths, unfinished.into_parts().0)
}

/// A folder with a mask that has a metadata condition is expanded into only the files that match
/// after reading the values.
///
/// Fails when: the metadata condition is dropped (every jpg is carried), or a missing value is
/// treated as a match.
#[test]
fn masked_expansion_evaluates_metadata() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[
            ("big.jpg", false),
            ("small.jpg", false),
            ("none.jpg", false),
            ("note.txt", false),
        ],
    );
    let resolver = widths(&[
        ("C:\\proj\\pics\\big.jpg", 4000),
        ("C:\\proj\\pics\\small.jpg", 800),
        ("C:\\proj\\pics\\note.txt", 4000),
    ]);

    let (paths, unfinished) = expand_with(
        vec![masked_dir("C:\\proj\\pics", "*.jpg width:>1000", &fs_dyn)],
        &resolver,
    );

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\pics\\big.jpg")]);
    assert!(
        unfinished.is_empty(),
        "a non-match is skipped silently: {unfinished:?}"
    );
}

/// The same judgment is made on the route of flatten copy / flatten move (`Descend::Flatten`) +
/// mask.
///
/// Fails when: only the mask of the Flatten arm drops the metadata condition.
#[test]
fn masked_flatten_evaluates_metadata() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[("big.jpg", false), ("small.jpg", false), ("sub", true)],
    );
    put_dir(&fs, "C:\\proj\\pics\\sub", &[("deep.jpg", false)]);
    let resolver = widths(&[
        ("C:\\proj\\pics\\big.jpg", 4000),
        ("C:\\proj\\pics\\small.jpg", 800),
        ("C:\\proj\\pics\\sub\\deep.jpg", 2000),
    ]);

    let (paths, unfinished) = expand_with(
        vec![masked_flatten_dir(
            "C:\\proj\\pics",
            "*.jpg width:>1000",
            &fs_dyn,
        )],
        &resolver,
    );

    assert_eq!(
        paths,
        vec![
            PathBuf::from("C:\\proj\\pics\\big.jpg"),
            PathBuf::from("C:\\proj\\pics\\sub\\deep.jpg"),
        ]
    );
    assert!(unfinished.is_empty(), "{unfinished:?}");
}

/// A masked **file** item (the form that a conditional operation delegated to the job) has its
/// metadata condition evaluated. If it does not match, it disappears from the expansion result and
/// is not put in `unfinished` either. If it matches, it remains.
///
/// Fails when: file items are passed unconditionally (non-matches remain), or matches are dropped.
#[test]
fn a_top_level_file_with_a_metadata_mask_is_evaluated() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\big.jpg"), b"x".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\small.jpg"), b"x".to_vec());
    let resolver = widths(&[("C:\\proj\\big.jpg", 4000), ("C:\\proj\\small.jpg", 800)]);
    let masked_file = |path: &str| {
        TransferSource::all_from(vec![PathBuf::from(path)], vec![leaf(path)], &fs_dyn)
            .remove(0)
            .with_subtree(Some(SubtreeFilter::Include(
                "*.jpg width:>1000".to_string(),
            )))
    };

    let (paths, unfinished) = expand_with(
        vec![
            masked_file("C:\\proj\\big.jpg"),
            masked_file("C:\\proj\\small.jpg"),
        ],
        &resolver,
    );

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\big.jpg")]);
    assert!(
        unfinished.is_empty(),
        "nothing is carried silently: {unfinished:?}"
    );
}

/// A resolver that counts calls each time it reads, and raises the abort at the first one.
struct CancellingResolver<'a> {
    cancel: &'a AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
}

impl crate::application::roles_updater::RoleResolver for CancellingResolver<'_> {
    fn resolve(
        &self,
        _item: &crate::application::roles_updater::RoleItem,
        _kind: crate::application::roles_updater::RoleKind,
    ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
        self.calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(crate::application::roles_updater::RoleValue::Metadata(None))
    }
}

/// The abort is also looked at between the metadata reads (#2577) of directly selected files. If
/// it is aborted during the read of the first, it exits with `OperationCancelled` without reading
/// the second.
///
/// Fails when: the abort is not looked at in the item loop (it does not stop until all the chosen
/// files have been read).
#[test]
fn reading_top_level_files_stops_at_cancellation() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\a.jpg"), b"x".to_vec());
    fs.set_read_data(PathBuf::from("C:\\proj\\b.jpg"), b"x".to_vec());
    let masked_file = |path: &str| {
        TransferSource::all_from(vec![PathBuf::from(path)], vec![leaf(path)], &fs_dyn)
            .remove(0)
            .with_subtree(Some(SubtreeFilter::Include(
                "*.jpg width:>1000".to_string(),
            )))
    };
    let cancel = AtomicBool::new(false);
    let resolver = CancellingResolver {
        cancel: &cancel,
        calls: Default::default(),
    };
    let mut unfinished = crate::application::job_manager::UnfinishedRows::new();

    let res = super::super::flatten_descend::expand_descended(
        &[
            masked_file("C:\\proj\\a.jpg"),
            masked_file("C:\\proj\\b.jpg"),
        ],
        &|_| {},
        &cancel,
        &mut unfinished,
        &resolver,
        None,
    );

    assert!(matches!(res, Err(AppError::OperationCancelled)));
    assert_eq!(
        resolver.calls.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the second is not read after the abort"
    );
}

/// Runs a job and returns the report the job wrote as is (`run_job_watching` returns only
/// `unfinished`).
fn run_job_full(
    job: &dyn FileJob,
) -> (
    Result<(), AppError>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx.transfer_report.borrow_mut().take();
    (res, report)
}

/// If a transfer with an inclusion mask ends without carrying anything, `nothing_matched` is set
/// in the report (#2577). If there is a match, it is not set. Both copy and move are checked.
///
/// Fails when: 0 items are not reported (an approved transfer ends silently doing nothing), or it
/// is set although there is a match.
#[test]
fn a_masked_transfer_that_matches_nothing_reports_it() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(&fs, "C:\\proj\\a", &[("w.txt", false)]);
    put_dir(&fs, "C:\\proj\\b", &[("x.jpg", false)]);

    for is_move in [false, true] {
        let job = |items: Vec<TransferSource>| -> Box<dyn FileJob> {
            if is_move {
                Box::new(move_job(items, &fs_dyn))
            } else {
                Box::new(copy_job(items, &fs_dyn))
            }
        };
        let (res, report) =
            run_job_full(job(vec![masked_dir("C:\\proj\\a", "*.jpg", &fs_dyn)]).as_ref());
        res.expect("the job should succeed even with zero matches");
        let report = report.expect("a report is always written");
        assert!(report.nothing_matched, "is_move={is_move}");
        assert!(report.has_anything(), "it reaches the UI");

        let (_, report) =
            run_job_full(job(vec![masked_dir("C:\\proj\\b", "*.jpg", &fs_dyn)]).as_ref());
        assert!(!report.unwrap().nothing_matched, "is_move={is_move}");
    }
}

/// The "collecting" progress (`ByteProgressScope::Collecting`) arrives only when the expansion
/// drags on (#2577). It is not sent for an expansion that finishes instantly (so the progress
/// dialog does not cut in before the overwrite confirmation).
///
/// Fails when: it is not sent even when it drags on (the dialog does not appear with the
/// processed count at 0, and it cannot be canceled), or it is sent even for a fast expansion.
#[test]
fn a_slow_expansion_reports_collecting_progress() {
    struct SlowResolver;
    impl crate::application::roles_updater::RoleResolver for SlowResolver {
        fn resolve(
            &self,
            _item: &crate::application::roles_updater::RoleItem,
            _kind: crate::application::roles_updater::RoleKind,
        ) -> Result<crate::application::roles_updater::RoleValue, AppError> {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok(crate::application::roles_updater::RoleValue::Metadata(None))
        }
    }
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    put_dir(
        &fs,
        "C:\\proj\\pics",
        &[("a.jpg", false), ("b.jpg", false), ("c.jpg", false)],
    );
    let collect = |resolver: &dyn crate::application::roles_updater::RoleResolver| {
        let seen = std::sync::Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let mut unfinished = crate::application::job_manager::UnfinishedRows::new();
        super::super::flatten_descend::expand_descended(
            &[masked_dir("C:\\proj\\pics", "*.jpg width:>1000", &fs_dyn)],
            &|info: ProgressInfo| seen.lock().unwrap().push(info),
            &cancel,
            &mut unfinished,
            resolver,
            None,
        )
        .expect("the expansion should succeed");
        seen.into_inner()
            .unwrap()
            .into_iter()
            .filter(|i| i.byte_scope == crate::domain::file_system::ByteProgressScope::Collecting)
            .count()
    };

    // 3 items × 300ms: by the time the 2nd is examined, 0.5 seconds have passed. The matches stay
    // at 0 (no value), so this also checks at the same time that the notification is by time and
    // not by the number of matches. That nothing is sent for a fast expansion is checked by
    // `the_collect_ticker_waits_and_throttles`, which does not rely on the wall clock.
    assert!(
        collect(&SlowResolver) >= 1,
        "an expansion that dragged on reports collecting"
    );
}

/// Throttling of "collecting" (#2577). Nothing is sent until 0.5 seconds after the start, and
/// after one is sent, nothing is sent until 250ms has elapsed. After it starts notifying, the
/// existing collecting notifications are also carried as Collecting (so the speed row does not
/// flicker).
///
/// Fails when: it is sent even for a fast expansion (the dialog cuts in before the overwrite
/// confirmation), it is sent for every item without throttling, or the existing notifications are
/// still sent as Item after it starts notifying.
#[test]
fn the_collect_ticker_waits_and_throttles() {
    use crate::domain::file_system::ByteProgressScope;
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |info: ProgressInfo| seen.lock().unwrap().push(info.byte_scope);

    let mut fresh = super::super::flatten_descend::CollectTicker::new();
    fresh.tick(0, "a.jpg", &progress);
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing is sent right after starting"
    );
    assert_eq!(fresh.scope(), ByteProgressScope::Item);

    let mut slow = super::super::flatten_descend::CollectTicker::started_at(
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    );
    slow.tick(0, "a.jpg", &progress);
    slow.tick(0, "b.jpg", &progress);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![ByteProgressScope::Collecting],
        "when it drags on it is sent, and the 2nd item right after is throttled"
    );
    assert_eq!(slow.scope(), ByteProgressScope::Collecting);
}

/// A file with a mask that does not read metadata (`*.png`) passes through even if the name does
/// not match (the conventional rule that a directly selected file is always a target).
///
/// Fails when: even a mask without a metadata condition is applied to file items.
#[test]
fn a_top_level_file_without_metadata_mask_passes_through() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    fs.set_read_data(PathBuf::from("C:\\proj\\a.jpg"), b"x".to_vec());
    let item = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\a.jpg")],
        vec!["a.jpg".to_string()],
        &fs_dyn,
    )
    .remove(0)
    .with_subtree(Some(SubtreeFilter::Include("*.png".to_string())));

    let (paths, unfinished) = expand_with(vec![item], &widths(&[]));

    assert_eq!(paths, vec![PathBuf::from("C:\\proj\\a.jpg")]);
    assert!(unfinished.is_empty());
}

/// Reads a real JPEG file with the conditional-deletion scan job and returns only width > 1000.
///
/// Fails when: the production resolver is not connected (the metadata condition always fails to
/// match, giving 0 items). In an environment without a property handler, 0 items is correct (the
/// same treatment as the tests of the search FS).
#[cfg(windows)]
#[test]
fn filtered_delete_scan_reads_real_jpeg_metadata() {
    use crate::infrastructure::item_metadata::fixtures::{handler_registered, jpeg_bytes_with};
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("big.jpg"),
        jpeg_bytes_with(4000, 100, "2024:05:06 10:00:00"),
    )
    .unwrap();
    std::fs::write(
        temp.path().join("small.jpg"),
        jpeg_bytes_with(800, 100, "2024:05:06 10:00:00"),
    )
    .unwrap();
    let fs_dyn: Arc<dyn FileSystem> =
        Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());

    // The job (`FilteredDeleteScanJob`) is actually run — this checks even that `jobs.rs` passes
    // the production resolver (calling the expansion function directly cannot catch a missing
    // wire).
    let collected = Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default()));
    run_job(FilteredDeleteScanJob {
        items: vec![masked_dir(
            &temp.path().to_string_lossy(),
            "*.jpg width:>1000",
            &fs_dyn,
        )],
        collected: collected.clone(),
    })
    .unwrap();
    let scan = collected.lock().unwrap().clone();
    let names: Vec<String> = scan.files.into_iter().map(|f| f.name).collect();

    assert_eq!(scan.unfinished_count, 0);
    if handler_registered(".jpg") {
        assert_eq!(names, vec!["big.jpg".to_string()]);
    } else {
        assert!(
            names.is_empty(),
            "without a handler it should be 0 items: {names:?}"
        );
    }
}

/// Rows missed at the entry of the descent (the origin cannot be fetched, or the origin's
/// enumeration failed) are carried in the report paired with **the FS of that item itself**
/// (#2648). In a cross-aggregation list, the same boundary path from different FSs is mixed into
/// one transfer, so unless the FS is attached per row, a retry runs on the FS of a different
/// connection.
///
/// The same path `C:\proj\img` is produced from two different FSs; the first is made a `get_item`
/// failure (the origin cannot be fetched), and the second an enumeration failure.
///
/// Fails when: no FS is attached to the descent rows (the lengths do not match) / the FS of the
/// first item is attached to every row / the row on the `continue` route (the row whose origin
/// cannot be fetched) is attached to the FS of the next item.
#[test]
fn descent_rows_carry_the_fs_of_the_item_they_came_from() {
    use crate::application::job_manager::UnfinishedRows;
    let fs1 = Arc::new(MockFileSystem::new(vec![]));
    let fs2 = Arc::new(MockFileSystem::new(vec![]));
    let fs1_dyn: Arc<dyn FileSystem> = fs1.clone();
    let fs2_dyn: Arc<dyn FileSystem> = fs2.clone();
    put_dir(&fs1, "C:\\proj\\img", &[("y.png", false)]);
    fs1.set_get_item_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());
    fs2.mark_as_dir(PathBuf::from("C:\\proj\\img"));
    fs2.set_error(PathBuf::from("C:\\proj\\img"), "boom".to_string());

    let items = vec![
        marked_dir("C:\\proj\\img", "", &fs1_dyn),
        marked_dir("C:\\proj\\img", "", &fs2_dyn),
    ];
    let cancel = AtomicBool::new(false);
    let mut rows = UnfinishedRows::new();
    super::super::flatten_descend::expand_descended(
        &items,
        &|_| {},
        &cancel,
        &mut rows,
        &crate::infrastructure::item_metadata::MetadataResolver,
        None,
    )
    .expect("the expansion should succeed");
    let (unfinished, fs) = rows.into_parts();

    assert_eq!(unfinished.len(), 2, "{unfinished:?}");
    assert_eq!(fs.len(), unfinished.len());
    assert!(
        crate::domain::file_system::is_same_filesystem(fs[0].0.as_ref(), fs1_dyn.as_ref()),
        "the 1st item (origin cannot be fetched) has the first FS"
    );
    assert!(
        crate::domain::file_system::is_same_filesystem(fs[1].0.as_ref(), fs2_dyn.as_ref()),
        "the 2nd item (origin's enumeration failed) has the second FS"
    );
}
