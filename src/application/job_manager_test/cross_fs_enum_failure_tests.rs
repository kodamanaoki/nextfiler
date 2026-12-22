//! How a failure to enumerate a folder is handled in a copy / move across FSs (#2625).
//!
//! The failure row names the **leaf where it stopped** (folder / file) (#2632). If it pointed
//! only at the top level, the list would not show where in a huge folder the failure happened.
//! `top_src` stays the top level. **Descendants within the same top level that had not been
//! tried yet** are listed as "untried" rows — retrying the leaf's row carries only that leaf, so
//! if they were dropped the siblings would vanish from both the list and the retry.
//!
//! If an enumeration failure is silently discarded, the top level becomes `Copied` while
//! children that were not carried remain, and Move reads that as "safe to delete" and deletes
//! the source along with them. It is aligned with the same fail-fast as a failure to read or
//! write a child file, and the top level's outcome becomes `Failed`.

use super::super::{
    CopyJob, FileJob, ItemOutcome, ItemOutcomeKind, JobContext, MoveJob, TransferReport,
    TransferSource, cross_fs_copy_items,
};
use crate::domain::file_system::{Descend, FileItem, FileSystem, UnfinishedItem, UnfinishedKind};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn item(path: &str, name: &str, file_type: crate::domain::FileType) -> FileItem {
    FileItem::new(name.to_string(), PathBuf::from(path), file_type, 4, None, 0)
}

/// Source: `C:\src\dir\{a.txt, sub\}` and the standalone `C:\src\solo.txt`.
///
/// Enumeration fails only for the folders listed in `fail` (`set_error` makes `list_directory`
/// fail and lets `get_item` through; other per-path operations such as delete and rename fail
/// too). Folders that are not to fail are populated with contents.
fn source(fail: &[&str]) -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\dir",
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\sub",
        "C:\\src\\dir\\sub\\b.txt",
        "C:\\src\\solo.txt",
    ]));
    let listings = [
        (
            "C:\\src\\dir",
            vec![
                item(
                    "C:\\src\\dir\\a.txt",
                    "a.txt",
                    crate::domain::FileType::File,
                ),
                item(
                    "C:\\src\\dir\\sub",
                    "sub",
                    crate::domain::FileType::Directory,
                ),
            ],
        ),
        (
            "C:\\src\\dir\\sub",
            vec![item(
                "C:\\src\\dir\\sub\\b.txt",
                "b.txt",
                crate::domain::FileType::File,
            )],
        ),
    ];
    for (dir, children) in listings {
        src.mark_as_dir(PathBuf::from(dir));
        if fail.contains(&dir) {
            src.set_error(PathBuf::from(dir), "access denied".to_string());
        } else {
            src.set_directory_listing(PathBuf::from(dir), children);
        }
    }
    for p in [
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\sub\\b.txt",
        "C:\\src\\solo.txt",
    ] {
        src.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    src
}

fn dest() -> Arc<MockFileSystem> {
    Arc::new(MockFileSystem::new(vec!["C:\\dest"]))
}

/// Runs `cross_fs_copy_items` directly (the merge point of the 3 entry points: Copy / Move /
/// sync).
fn copy(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
) -> (
    Vec<ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
) {
    copy_with(src, dest, srcs, None)
}

/// A version of [`copy`] that lets you specify the top level's destination name (#1479).
fn copy_with(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
    dest_names: Option<&[Option<String>]>,
) -> (
    Vec<ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    cross_fs_copy_items(
        srcs.iter().map(PathBuf::from).collect(),
        None,
        dest_names,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    )
}

/// The `top_src` of the `Failed` rows in the list.
fn failed_rows(unfinished: &[UnfinishedItem]) -> Vec<PathBuf> {
    unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .map(|u| u.top_src.clone())
        .collect()
}

/// Checks that there is exactly one `Failed` row and returns it.
fn only_failed(unfinished: &[UnfinishedItem]) -> &UnfinishedItem {
    let rows: Vec<&UnfinishedItem> = unfinished
        .iter()
        .filter(|u| matches!(u.kind, UnfinishedKind::Failed { .. }))
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "there is not exactly one Failed row: {unfinished:?}"
    );
    rows[0]
}

/// If a folder below cannot be enumerated, that item is listed as `Failed` and the job fails.
///
/// An implementation that discards the enumeration's `Err` (before #2625) ends with `Copied`, an
/// empty list and `Ok`, and "the copy succeeded" even though the destination lacks the contents
/// of `sub`.
#[test]
fn copy_reports_a_subfolder_that_cannot_be_listed() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(
        res.is_err(),
        "the enumeration failure was returned as success"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true, .. },
                ..
            }]
        ),
        "an item that could not be enumerated is treated as completely copied: {outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
    // The failure row names the `sub` that could not be enumerated (not the top level `dir`).
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub"));
    assert_eq!(row.name, "sub");
    assert_eq!(row.rel_dir, vec!["dir".to_string()]);
}

/// The "untried" rows of the list, as `(src, rel_dir, top_src)`.
fn not_attempted_rows(unfinished: &[UnfinishedItem]) -> Vec<(PathBuf, Vec<String>, PathBuf)> {
    unfinished
        .iter()
        .filter(|u| u.kind == UnfinishedKind::NotAttempted)
        .map(|u| (u.src.clone(), u.rel_dir.clone(), u.top_src.clone()))
        .collect()
}

/// When it stops on a failure, **siblings within the same top level that had not been tried
/// yet** are listed as "untried".
///
/// The queue is LIFO, so among the children of `dir`, `sub` is taken out first and stops at its
/// enumeration — `a.txt` is never tried. Retrying the failure row (`sub`) carries only `sub`, so
/// in an implementation that does not push untried rows, `a.txt` vanishes from both the list and
/// the retry (self-review high).
#[test]
fn untried_siblings_are_listed_as_not_attempted() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert_eq!(
        not_attempted_rows(&unfinished),
        vec![(
            PathBuf::from("C:\\src\\dir\\a.txt"),
            vec!["dir".to_string()],
            PathBuf::from("C:\\src\\dir"),
        )]
    );
    let row = unfinished
        .iter()
        .find(|u| u.kind == UnfinishedKind::NotAttempted)
        .unwrap();
    assert_eq!(row.name, "a.txt");
    // Nothing was written to the destination (a row that is certain not to have been carried).
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("a.txt"))),
        "a.txt, which should be untried, was written"
    );
}

/// Even when it stops at a deep leaf, siblings still queued on the ancestor side are listed as
/// untried.
#[test]
fn untried_items_above_a_deep_failure_are_listed() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert_eq!(
        not_attempted_rows(&unfinished),
        vec![(
            PathBuf::from("C:\\src\\dir\\a.txt"),
            vec!["dir".to_string()],
            PathBuf::from("C:\\src\\dir"),
        )]
    );
}

/// No untried rows appear when the top level itself fails (it stopped before descending). They
/// do not appear on cancellation either.
#[test]
fn a_root_failure_has_no_untried_rows() {
    let src = source(&["C:\\src\\dir"]);
    let dest = dest();
    let (_outcomes, unfinished, _res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(not_attempted_rows(&unfinished).is_empty(), "{unfinished:?}");
}

/// The same `Failed` applies when the top-level folder itself cannot be enumerated.
#[test]
fn root_folder_that_cannot_be_listed_fails() {
    let src = source(&["C:\\src\\dir"]);
    let dest = dest();
    let (outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(
        res.is_err(),
        "the enumeration failure was returned as success"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true, .. },
                ..
            }]
        ),
        "{outcomes:?}"
    );
    assert_eq!(
        failed_rows(&unfinished),
        vec![PathBuf::from("C:\\src\\dir")]
    );
    // A failure of the top level itself is, as before, a top-level row (placed directly under the
    // destination).
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir"));
    assert!(row.rel_dir.is_empty(), "{:?}", row.rel_dir);
}

/// A Move that carries `solo.txt` first and `dir` afterwards.
fn move_job(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>) -> MoveJob {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let items = [("C:\\src\\solo.txt", "solo.txt"), ("C:\\src\\dir", "dir")]
        .into_iter()
        .map(|(path, name)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: src_fs.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    MoveJob {
        probe_sources: Vec::new(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

/// Runs one Move and returns `(whether it succeeded, the paths whose deletion was requested from
/// the source FS)`.
fn run_move(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>) -> (bool, Vec<PathBuf>) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &|_| {},
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let ok = move_job(src, dest).execute(&ctx).is_ok();
    let mut deleted: Vec<PathBuf> = src
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    deleted.sort();
    (ok, deleted)
}

/// The source of a folder whose contents could not be enumerated is not deleted even by Move
/// (the heart of the data loss).
#[test]
fn move_keeps_the_source_when_a_subfolder_cannot_be_listed() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (ok, deleted) = run_move(&src, &dest);

    assert!(!ok, "the enumeration failure was returned as success");
    assert!(
        !deleted.contains(&PathBuf::from("C:\\src\\dir")),
        "the source folder was deleted together with children that were not carried: {deleted:?}"
    );
}

/// The source of an item that finished being carried before the failure is deleted, as before.
///
/// This stops here the regression where, as a result of making it fail-fast, even the deletion
/// of items that finished being carried stops.
#[test]
fn move_still_deletes_items_copied_before_the_failure() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_ok, deleted) = run_move(&src, &dest);

    assert_eq!(deleted, vec![PathBuf::from("C:\\src\\solo.txt")]);
}

/// If a file below cannot be read, the failure row names that file (its placement is the column
/// of the enclosing container).
///
/// An implementation that does not note the leaf (before #2632) names `dir`, so `name` becomes
/// `dir` and `rel_dir` becomes empty.
#[test]
fn failed_file_in_subfolder_is_reported_as_the_leaf() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    assert_eq!(row.name, "b.txt");
    assert_eq!(row.rel_dir, vec!["dir".to_string(), "sub".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// The row's name is the **display name the enumeration returned**, and is not derived from the
/// end of `src`.
///
/// A name is needed even for a child whose `get_item` failed (all that is at hand then is the
/// enumeration's `FileItem::name`). An implementation that derives it from the end of the path
/// yields `b.txt`, which disagrees with the enumerated name `Listed B`.
#[test]
fn failed_get_item_uses_the_listed_name() {
    let src = source(&[]);
    src.set_directory_listing(
        PathBuf::from("C:\\src\\dir\\sub"),
        vec![item(
            "C:\\src\\dir\\sub\\b.txt",
            "Listed B",
            crate::domain::FileType::File,
        )],
    );
    src.set_get_item_error(
        PathBuf::from("C:\\src\\dir\\sub\\b.txt"),
        "boom".to_string(),
    );
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    assert_eq!(row.name, "Listed B");
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// When the container goes by a different name at the destination (the fold of a flatten copy,
/// #1479), `rel_dir` is pushed under that name.
///
/// If it were pushed under the source's name (`dir`), the retry's landing would point at a
/// folder that does not exist.
#[test]
fn failed_leaf_under_renamed_container_uses_placed_name() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let names = [Some("renamed".to_string())];
    let (_outcomes, unfinished, res) = copy_with(&src, &dest, &["C:\\src\\dir"], Some(&names));

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.name, "b.txt");
    assert_eq!(row.rel_dir, vec!["renamed".to_string(), "sub".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// Even for a flat-id source, the row's name is the enumerated name, and `top_src` is the top
/// level's id path.
///
/// An implementation that derives the name from `file_name()` yields `CHILD` (the id).
#[test]
fn flat_id_failed_leaf_carries_listed_name() {
    let src = Arc::new(MockFileSystem::new(vec!["gdrive://ROOT", "gdrive://CHILD"]));
    src.mark_as_dir(PathBuf::from("gdrive://ROOT"));
    src.set_directory_listing(
        PathBuf::from("gdrive://ROOT"),
        vec![item(
            "gdrive://CHILD",
            "Report.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("gdrive://CHILD"));
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let names = ["My Folder".to_string()];
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![PathBuf::from("gdrive://ROOT")],
        Some(&names),
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("gdrive://CHILD"));
    assert_eq!(row.name, "Report.txt");
    assert_eq!(row.top_src, PathBuf::from("gdrive://ROOT"));
}

/// If creating a child folder fails on an ID-based destination, the row names that folder.
///
/// An ID-based destination cannot proceed without the parent id, so the failure of `create_dir`
/// is propagated.
#[test]
fn id_based_dest_create_dir_failure_names_the_subfolder() {
    let src = source(&[]);
    let dest =
        Arc::new(MockFileSystem::new(vec!["C:\\dest"]).with_flat_id_children("C:\\dest", vec![]));
    dest.set_error(PathBuf::from("C:\\dest\\dir\\sub"), "denied".to_string());
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir"]);

    assert!(res.is_err());
    let row = only_failed(&unfinished);
    assert_eq!(row.src, PathBuf::from("C:\\src\\dir\\sub"));
    assert_eq!(row.name, "sub");
    assert_eq!(row.rel_dir, vec!["dir".to_string()]);
    assert_eq!(row.top_src, PathBuf::from("C:\\src\\dir"));
}

/// Even when canceled inside a folder, no failure row is pushed (what the user stopped is not
/// made a failure).
///
/// If the mechanism that notes the leaf also pushed a row on cancellation, an operation the user
/// stopped themselves would be listed as a "failure".
#[test]
fn cancel_inside_folder_adds_no_row() {
    let src = source(&[]);
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);
    let cancel = AtomicBool::new(false);
    // Cancel on the progress notification of the first file = it stops below the folder.
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\dir")],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(
        unfinished.is_empty(),
        "the cancellation became a row: {unfinished:?}"
    );
}

/// The source of a folder with a file below that could not be read is not deleted even by Move.
#[test]
fn move_keeps_the_source_when_a_leaf_fails() {
    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\dir\\sub\\b.txt"));
    let dest = dest();
    let (ok, deleted) = run_move(&src, &dest);

    assert!(!ok);
    assert!(
        !deleted.contains(&PathBuf::from("C:\\src\\dir")),
        "the source folder was deleted together with children that were not carried: {deleted:?}"
    );
}

// ---- #2638: items after the failure are listed as "untried" ----

/// A sequence of `(src, whether it is a failure row)`. For asserting the order.
fn rows_in_order(unfinished: &[UnfinishedItem]) -> Vec<(PathBuf, bool)> {
    unfinished
        .iter()
        .map(|u| {
            (
                u.src.clone(),
                matches!(u.kind, UnfinishedKind::Failed { .. }),
            )
        })
        .collect()
}

/// **Top-level items after** the failed top level are also listed as "untried".
///
/// Items after a fail-fast stop have never been tried. In an implementation that does not list
/// them, `solo.txt` vanishes from both the list and the retry. The order is: the failure row,
/// the untried ones of the same top level, the following top levels.
#[test]
fn later_top_level_items_are_listed_as_not_attempted() {
    let src = source(&["C:\\src\\dir\\sub"]);
    let dest = dest();
    let (_outcomes, unfinished, res) = copy(&src, &dest, &["C:\\src\\dir", "C:\\src\\solo.txt"]);

    assert!(res.is_err());
    assert_eq!(
        rows_in_order(&unfinished),
        vec![
            (PathBuf::from("C:\\src\\dir\\sub"), true),
            (PathBuf::from("C:\\src\\dir\\a.txt"), false),
            (PathBuf::from("C:\\src\\solo.txt"), false),
        ]
    );
    let solo = unfinished.last().unwrap();
    assert_eq!(solo.kind, UnfinishedKind::NotAttempted);
    assert_eq!(solo.name, "solo.txt");
    assert_eq!(solo.top_src, PathBuf::from("C:\\src\\solo.txt"));
    assert!(solo.rel_dir.is_empty());
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("solo.txt"))),
        "solo.txt, which should be untried, was written"
    );
}

/// The name of a following top level is looked up from `src_names` (with flat ids,
/// `file_name()` returns the id).
#[test]
fn later_top_level_rows_use_src_names() {
    let src = Arc::new(MockFileSystem::new(vec![
        "gdrive://ROOT",
        "gdrive://CHILD",
        "gdrive://SOLO",
    ]));
    src.mark_as_dir(PathBuf::from("gdrive://ROOT"));
    src.set_directory_listing(
        PathBuf::from("gdrive://ROOT"),
        vec![item(
            "gdrive://CHILD",
            "Report.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("gdrive://CHILD"));
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let names = ["My Folder".to_string(), "Solo Doc".to_string()];
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![
            PathBuf::from("gdrive://ROOT"),
            PathBuf::from("gdrive://SOLO"),
        ],
        Some(&names),
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(res.is_err());
    let row = unfinished
        .iter()
        .find(|u| u.kind == UnfinishedKind::NotAttempted)
        .expect("no untried row for the following item");
    assert_eq!(row.src, PathBuf::from("gdrive://SOLO"));
    assert_eq!(row.top_src, PathBuf::from("gdrive://SOLO"));
    assert_eq!(row.name, "Solo Doc");
}

/// On cancellation, following top levels are not listed (the same rule as #2632).
#[test]
fn cancel_adds_no_rows_for_later_items() {
    let src = source(&[]);
    let dest = dest();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, true);
    let cancel = AtomicBool::new(false);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let (_outcomes, unfinished, res) = cross_fs_copy_items(
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt"),
        ],
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        Some(&cancel),
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(unfinished.is_empty(), "{unfinished:?}");
}

/// A different source FS (`C:\other`). It can read `x.txt` / `y.txt`.
fn other_source() -> Arc<MockFileSystem> {
    let other = Arc::new(MockFileSystem::new(vec![
        "C:\\other\\x.txt",
        "C:\\other\\y.txt",
    ]));
    for p in ["C:\\other\\x.txt", "C:\\other\\y.txt"] {
        other.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    other
}

/// An item list arranged in separate groups in the order `dir` (`src1`) -> `x.txt`, `y.txt`
/// (`src2`).
fn two_group_items(src1: &Arc<MockFileSystem>, src2: &Arc<MockFileSystem>) -> Vec<TransferSource> {
    let fs1: Arc<dyn FileSystem> = src1.clone();
    let fs2: Arc<dyn FileSystem> = src2.clone();
    let mut items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs1,
    );
    items.extend(TransferSource::all_from(
        vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ],
        vec!["x.txt".to_string(), "y.txt".to_string()],
        &fs2,
    ));
    items
}

fn copy_job(items: Vec<TransferSource>, dest: &Arc<MockFileSystem>) -> CopyJob {
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    CopyJob {
        probe_sources: Vec::new(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    }
}

/// Runs the job and takes out the `TransferReport`. With `cancel_on_progress`, the cancellation
/// is raised on the first progress notification.
fn run_report(
    job: impl FileJob,
    cancel_on_progress: bool,
) -> (Result<(), crate::domain::error::AppError>, TransferReport) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        if cancel_on_progress {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let report = ctx
        .transfer_report
        .borrow_mut()
        .take()
        .expect("TransferReport was not written");
    (res, report)
}

/// **All rows** of the list are, in order, the failure row (sub), the untried one of the same top
/// level (a.txt) and the following group (x, y), and the rows of the following group resolve to
/// their owner. All rows are checked in order to also catch a regression where an item of the
/// first group is listed twice as untried, or a broken order.
fn assert_later_group_rows(report: &TransferReport) {
    assert_eq!(
        rows_in_order(&report.unfinished),
        vec![
            (PathBuf::from("C:\\src\\dir\\sub"), true),
            (PathBuf::from("C:\\src\\dir\\a.txt"), false),
            (PathBuf::from("C:\\other\\x.txt"), false),
            (PathBuf::from("C:\\other\\y.txt"), false),
        ],
        "{:?}",
        report.unfinished
    );
    let rows: Vec<&UnfinishedItem> = report
        .unfinished
        .iter()
        .filter(|u| u.src.starts_with("C:\\other"))
        .collect();
    for row in rows {
        assert_eq!(row.kind, UnfinishedKind::NotAttempted);
        assert!(row.rel_dir.is_empty());
        assert_eq!(row.top_src, row.src);
        assert!(
            report.sources.iter().any(|s| s.path == row.top_src),
            "the top_src of the untried row is not in sources: {row:?}"
        );
    }
}

/// Copy: if the first group stops on a failure, the items of the second group are listed as
/// untried.
///
/// In an implementation that pushes nothing at the seam between groups, x and y appear in
/// neither the list nor the retry.
#[test]
fn copy_job_lists_items_of_later_groups() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), false);

    assert!(res.is_err());
    assert_later_group_rows(&report);
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::OpenWrite(p, _) if p.ends_with("x.txt"))),
        "x.txt, which should be untried, was written"
    );
}

/// Move: likewise the following group is listed as untried, and its sources are not deleted.
#[test]
fn move_job_lists_later_groups_and_keeps_their_sources() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: two_group_items(&src1, &src2),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let (res, report) = run_report(job, false);

    assert!(res.is_err());
    assert_later_group_rows(&report);
    assert!(
        !src2
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::DeleteItems(_))),
        "deleted the source of an untried item: {:?}",
        src2.get_calls()
    );
}

/// If it stops because the group's intermediate folder (hierarchy-preserving copy, #1645) could
/// not be created at the destination, **the group's own items too** are listed as untried (the
/// transfer was not started). Items of groups that could be carried earlier are not listed.
///
/// In an implementation that counts "started" before `ensure_dest_subdir`, the `y.txt` of the
/// group that stopped vanishes from the list (the very symptom of #2638).
#[test]
fn group_whose_dest_folder_cannot_be_made_is_listed_as_not_attempted() {
    let src = other_source();
    let dest =
        Arc::new(MockFileSystem::new(vec!["C:\\dest"]).with_flat_id_children("C:\\dest", vec![]));
    dest.set_error(PathBuf::from("C:\\dest\\deep"), "denied".to_string());
    let fs: Arc<dyn FileSystem> = src.clone();
    let mut items = TransferSource::all_from(
        vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ],
        vec!["x.txt".to_string(), "y.txt".to_string()],
        &fs,
    );
    // Only `y.txt` is placed under the destination's `deep` = a separate group.
    items[1].rel_dir = vec!["deep".to_string()];
    let (res, report) = run_report(copy_job(items, &dest), false);

    assert!(res.is_err());
    assert_eq!(
        rows_in_order(&report.unfinished),
        vec![(PathBuf::from("C:\\other\\y.txt"), false)],
        "{:?}",
        report.unfinished
    );
    let row = &report.unfinished[0];
    assert_eq!(row.kind, UnfinishedKind::NotAttempted);
    assert!(report.sources.iter().any(|s| s.path == row.top_src));
}

/// If canceled in the first group, the rows of the second group do not appear.
#[test]
fn cancelled_group_loop_adds_no_rows() {
    let src1 = source(&[]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), true);

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(report.unfinished.is_empty(), "{:?}", report.unfinished);
}

/// Even with an item list expanded by descent aggregation, the `top_src` of the untried rows
/// after a failure is in `sources` (after expansion).
///
/// If it is not, retrying from the list cannot resolve the owner and nothing happens (#1984).
#[test]
fn flattened_items_after_failure_resolve_to_their_owner() {
    let src = Arc::new(MockFileSystem::new(vec![]));
    src.mark_as_dir(PathBuf::from("C:\\proj\\img"));
    let children = ["f1.png", "f2.png", "f3.png"]
        .iter()
        .map(|n| {
            let path = PathBuf::from("C:\\proj\\img").join(n);
            src.set_read_data(path.clone(), b"x".to_vec());
            src.set_open_read_unsupported(path.clone());
            FileItem::new(
                (*n).to_string(),
                path,
                crate::domain::FileType::File,
                1,
                None,
                0,
            )
        })
        .collect();
    src.set_directory_listing(PathBuf::from("C:\\proj\\img"), children);
    let fs: Arc<dyn FileSystem> = src.clone();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\img")],
        vec!["img".to_string()],
        &fs,
    )
    .into_iter()
    .map(|s| s.with_descend(Some(Descend::Flatten { separator: '_' })))
    .collect();
    let dest = dest();
    let (res, report) = run_report(copy_job(items, &dest), false);

    assert!(res.is_err());
    let not_attempted: Vec<&UnfinishedItem> = report
        .unfinished
        .iter()
        .filter(|u| u.kind == UnfinishedKind::NotAttempted)
        .collect();
    assert_eq!(not_attempted.len(), 2, "{:?}", report.unfinished);
    for row in not_attempted {
        assert!(
            report.sources.iter().any(|s| s.path == row.top_src),
            "top_src is not in the expanded sources: {row:?} / {:?}",
            report.sources.iter().map(|s| &s.path).collect::<Vec<_>>()
        );
    }
}

// ---- #2648: the source FS of each row ----

/// The report's `unfinished_src_fs` has the same order and count as `unfinished`, and each row
/// points at the FS of `expected(row)`.
fn assert_row_fs(
    report: &TransferReport,
    expected: impl Fn(&UnfinishedItem) -> Arc<dyn FileSystem>,
) {
    assert_eq!(
        report.unfinished_src_fs.len(),
        report.unfinished.len(),
        "unfinished_src_fs has the same count as unfinished: {:?}",
        report.unfinished
    );
    for (row, fs) in report.unfinished.iter().zip(&report.unfinished_src_fs) {
        let want = expected(row);
        assert!(
            crate::domain::file_system::is_same_filesystem(fs.0.as_ref(), want.as_ref()),
            "row {row:?} carries the FS of another group"
        );
    }
}

/// Provides the same path `C:\src\dir` from two FSs that are separate instances (reproducing a
/// cross-aggregation list). The first stops on a failure to enumerate `sub`, and the second
/// becomes untried.
fn same_path_two_fs_items(
    src1: &Arc<MockFileSystem>,
    src2: &Arc<MockFileSystem>,
) -> Vec<TransferSource> {
    let fs1: Arc<dyn FileSystem> = src1.clone();
    let fs2: Arc<dyn FileSystem> = src2.clone();
    let mut items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs1,
    );
    items.extend(TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\dir")],
        vec!["dir".to_string()],
        &fs2,
    ));
    items
}

fn same_path_report_fs_check(
    report: &TransferReport,
    fs1: &Arc<dyn FileSystem>,
    fs2: &Arc<dyn FileSystem>,
) {
    // The failure row (sub) and the untried one of the same top level (a.txt) belong to the first
    // FS, and the following group's `C:\src\dir` (the same path as the first) belongs to the
    // second FS.
    assert_eq!(report.unfinished.len(), 3, "{:?}", report.unfinished);
    assert_row_fs(report, |row| {
        if row.kind == UnfinishedKind::NotAttempted && row.src == Path::new("C:\\src\\dir") {
            fs2.clone()
        } else {
            fs1.clone()
        }
    });
}

/// Even when the same boundary path is mixed in from two FSs, each row of the list carries
/// **its own group's FS** (#2648). The Copy side.
///
/// Fails when: the FS is not pushed (the length does not match), the first group's FS is
/// attached to every row, or untried rows get the failed group's FS instead of each group's FS.
#[test]
fn unfinished_rows_carry_their_group_fs_copy() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = source(&[]);
    let dest = dest();
    let (res, report) = run_report(copy_job(same_path_two_fs_items(&src1, &src2), &dest), false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    same_path_report_fs_check(&report, &fs1, &fs2);
}

/// The Move side of [`unfinished_rows_carry_their_group_fs_copy`] (`MoveJob`'s pushing is a
/// separate arm).
///
/// Fails when: the same as the copy side (only Move's pushing site forgets or mixes up the FS).
#[test]
fn unfinished_rows_carry_their_group_fs_move() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = source(&[]);
    let dest = dest();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: same_path_two_fs_items(&src1, &src2),
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: false,
    };
    let (res, report) = run_report(job, false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    same_path_report_fs_check(&report, &fs1, &fs2);
}

/// Route (c): `untried_group_rows` after stopping on the first group's failure. The untried rows
/// of following groups (a different FS, a different path) carry the item's own FS.
///
/// Fails when: untried rows get the failed group's FS, or the FS column shifts across groups.
#[test]
fn untried_group_rows_carry_the_fs_of_their_own_group() {
    let src1 = source(&["C:\\src\\dir\\sub"]);
    let src2 = other_source();
    let dest = dest();
    let (res, report) = run_report(copy_job(two_group_items(&src1, &src2), &dest), false);
    assert!(res.is_err());
    let (fs1, fs2): (Arc<dyn FileSystem>, Arc<dyn FileSystem>) = (src1, src2);
    assert_eq!(report.unfinished.len(), 4, "{:?}", report.unfinished);
    assert_row_fs(&report, |row| {
        if row.src.starts_with("C:\\other") {
            fs2.clone()
        } else {
            fs1.clone()
        }
    });
}

// -------------------------------------------------------------------------
// Cleanup of a transfer that failed or was interrupted midway (#2633)
// -------------------------------------------------------------------------

/// Source: `C:\src\d\{sub\x.txt, bad.txt}`. All items have a modification time.
///
/// Enumeration is in the order `[bad.txt, sub]`, and since the queue is LIFO, `sub` is carried
/// first (writing `x.txt`) and it finally stops at `bad.txt`. `bad.txt` cannot be read
/// (`open_read` fails).
fn source_with_times() -> Arc<MockFileSystem> {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = Arc::new(
        MockFileSystem::new(vec![
            "C:\\src\\d",
            "C:\\src\\d\\sub",
            "C:\\src\\d\\sub\\x.txt",
            "C:\\src\\d\\bad.txt",
        ])
        .item_last_modified(stamp),
    );
    src.mark_as_dir(PathBuf::from("C:\\src\\d"));
    src.mark_as_dir(PathBuf::from("C:\\src\\d\\sub"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d"),
        vec![
            item(
                "C:\\src\\d\\bad.txt",
                "bad.txt",
                crate::domain::FileType::File,
            ),
            item("C:\\src\\d\\sub", "sub", crate::domain::FileType::Directory),
        ],
    );
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d\\sub"),
        vec![item(
            "C:\\src\\d\\sub\\x.txt",
            "x.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_read_data(PathBuf::from("C:\\src\\d\\sub\\x.txt"), b"data".to_vec());
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\d\\bad.txt"));
    src
}

/// A destination that accepts modification time changes.
fn timestamp_dest() -> Arc<MockFileSystem> {
    Arc::new(
        MockFileSystem::new(vec!["C:\\dest"])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    )
}

/// The paths of the `update_timestamps` calls that reached the destination (in call order).
fn stamped(dest: &Arc<MockFileSystem>) -> Vec<PathBuf> {
    dest.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::UpdateTimestamps(p) => Some(p),
            _ => None,
        })
        .collect()
}

/// Runs `cross_fs_copy_items` with `preserve_dir_timestamps = true`.
/// When `cancel` is given, it is raised on the first progress notification (interrupting below
/// the folder).
fn copy_preserving_dir_times(
    src: &Arc<MockFileSystem>,
    dest: &Arc<MockFileSystem>,
    srcs: &[&str],
    cancel: Option<&AtomicBool>,
) -> (
    Vec<ItemOutcome>,
    Vec<UnfinishedItem>,
    Result<(), crate::domain::error::AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let progress = |_: crate::domain::file_system::ProgressInfo| {
        if let Some(c) = cancel {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    cross_fs_copy_items(
        srcs.iter().map(PathBuf::from).collect(),
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &progress,
        cancel,
        &mut conflict,
        true,
        None,
        None,
    )
}

/// Even when it fails midway, the modification times of the folders created so far (`d` and
/// `d\sub`) are written back.
///
/// In an implementation that places the write-back only on a full run (before #2633), the time
/// of `d\sub`, advanced when `x.txt` was written, stays at the transfer time. Note that the
/// value written back (the source's time) is not in the mock's log, so this checks only "which
/// paths it reached".
#[test]
fn failed_item_restores_times_of_folders_it_created() {
    let src = source_with_times();
    let dest = timestamp_dest();
    let (_outcomes, _unfinished, res) =
        copy_preserving_dir_times(&src, &dest, &["C:\\src\\d"], None);

    assert!(
        res.is_err(),
        "the failure of bad.txt was returned as success"
    );
    let dirs: Vec<PathBuf> = stamped(&dest)
        .into_iter()
        .filter(|p| p.extension().is_none())
        .collect();
    // Application is children first (`apply_modified` goes in reverse order).
    assert_eq!(
        dirs,
        vec![
            PathBuf::from("C:\\dest\\d\\sub"),
            PathBuf::from("C:\\dest\\d")
        ]
    );
}

/// When the user interrupts, the folders' modification times are not written back (not a single
/// `update_timestamps` arrives).
///
/// An implementation that writes back even on interruption touches the destination (a round trip
/// on the cloud) after the operation was stopped.
#[test]
fn cancelled_item_does_not_restore_folder_times() {
    let src = source_with_times();
    let dest = timestamp_dest();
    let cancel = AtomicBool::new(false);
    let (_outcomes, _unfinished, res) =
        copy_preserving_dir_times(&src, &dest, &["C:\\src\\d"], Some(&cancel));

    assert!(matches!(
        res,
        Err(crate::domain::error::AppError::OperationCancelled)
    ));
    assert!(
        stamped(&dest).is_empty(),
        "wrote back the times despite the interruption: {:?}",
        stamped(&dest)
    );
}

/// A failed item carries, in `wrote`, whether it wrote to the destination before failing.
///
/// A failure after writing a child is `wrote: true`. When the top-level file itself fails at
/// `open_read`, nothing has been created at the destination (`open_read` comes before
/// `create_file` / `open_write`), so it is `wrote: false`.
#[test]
fn failed_item_reports_what_it_wrote() {
    let src = source_with_times();
    let dst = dest();
    let (outcomes, _unfinished, res) = copy(&src, &dst, &["C:\\src\\d"]);
    assert!(res.is_err());
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true, .. },
                ..
            }]
        ),
        "wrote is not set although what was written remains: {outcomes:?}"
    );

    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\solo.txt"));
    let dst = dest();
    let (outcomes, _unfinished, res) = copy(&src, &dst, &["C:\\src\\solo.txt"]);
    assert!(res.is_err());
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: false, .. },
                ..
            }]
        ),
        "wrote is set although nothing was written: {outcomes:?}"
    );
}

/// Runs the job and takes out `transfer_undo` (the material for the history).
fn run_undo(
    job: impl FileJob,
) -> (
    Result<(), crate::domain::error::AppError>,
    crate::application::job_manager::TransferUndoInfo,
) {
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let progress = |_: crate::domain::file_system::ProgressInfo| {};
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let info = ctx
        .transfer_undo
        .borrow_mut()
        .take()
        .expect("TransferUndoInfo was not written");
    (res, info)
}

/// What a copy that failed midway left at the destination is reflected in `changed_any` of the
/// history material the job writes out (`TransferUndoInfo`) (#2633). It is not reflected in the
/// records that can be undone (`items`). It is not set if the copy failed without writing
/// anything.
///
/// Fails when: the accumulator's mark is not written out by `finish` (reverting to
/// `changed_any: false`) — the history side cannot receive the material for discarding Redo, and
/// a stale Redo survives although something was left behind.
#[test]
fn copy_job_failure_with_writes_reports_changed_any() {
    let src = source_with_times();
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dst = dest();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\d")],
        vec!["d".to_string()],
        &src_fs,
    );
    let (res, info) = run_undo(copy_job(items, &dst));
    assert!(res.is_err());
    assert!(
        info.changed_any,
        "what was left at the destination did not arrive as a real change"
    );
    assert!(info.items.is_empty(), "{:?}", info.items);

    let src = source(&[]);
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\solo.txt"));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dst = dest();
    let items = TransferSource::all_from(
        vec![PathBuf::from("C:\\src\\solo.txt")],
        vec!["solo.txt".to_string()],
        &src_fs,
    );
    let (res, info) = run_undo(copy_job(items, &dst));
    assert!(res.is_err());
    assert!(
        !info.changed_any,
        "a failure that wrote nothing has become a real change"
    );
}

/// If it fails right after merging into an existing folder, nothing was created, but the
/// existing folder's time changes through the write-back. That too is counted in `wrote` as a
/// real change (PR#2659 review P2).
///
/// The source is only `C:\src\d\bad.txt`, and `bad.txt` cannot be read (`open_read` comes before
/// `create_file` / `open_write`, so nothing is created at the destination). `C:\dest\d` already
/// exists at the destination.
///
/// Fails when: the write-back of times on failure is not reflected in `wrote` — it becomes
/// `Failed { wrote: false }`, and a stale Redo survives although the existing folder's time was
/// changed.
#[test]
fn failed_merge_that_restamps_an_existing_folder_counts_as_written() {
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let src = Arc::new(
        MockFileSystem::new(vec!["C:\\src\\d", "C:\\src\\d\\bad.txt"]).item_last_modified(stamp),
    );
    src.mark_as_dir(PathBuf::from("C:\\src\\d"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\d"),
        vec![item(
            "C:\\src\\d\\bad.txt",
            "bad.txt",
            crate::domain::FileType::File,
        )],
    );
    src.set_open_read_unsupported(PathBuf::from("C:\\src\\d\\bad.txt"));
    let dst = Arc::new(
        MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\d"])
            .timestamp_support(crate::domain::file_system::TimestampSupport::ModifiedOnly),
    );
    dst.mark_as_dir(PathBuf::from("C:\\dest\\d"));

    let (outcomes, _unfinished, res) = copy_preserving_dir_times(&src, &dst, &["C:\\src\\d"], None);

    assert!(res.is_err());
    assert_eq!(stamped(&dst), vec![PathBuf::from("C:\\dest\\d")]);
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Failed { wrote: true, .. },
                ..
            }]
        ),
        "wrote is not set although the existing folder's time was changed: {outcomes:?}"
    );
}
