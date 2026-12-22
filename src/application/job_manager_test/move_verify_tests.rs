//! Verification of moves across FSes (#2621) — match before deleting the source, and delete the
//! source only for items that matched.
//!
//! What must be protected is "do not delete the source while the destination is corrupt". It is
//! observed through the delete calls to the source FS ([`CallLog::DeleteItems`]) and the listing and
//! Undo material that the job wrote out.

use super::super::{FileJob, JobContext, MoveJob, TransferSource};
use crate::domain::file_system::{
    FileItem, FileSystem, ProgressInfo, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::OverwriteChoice;
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn file_item(path: &str, name: &str) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(path),
        crate::domain::FileType::File,
        4,
        None,
        0,
    )
}

/// Source: the folder `C:\src\dir\{a,b}.txt` and a standalone `C:\src\solo.txt` (all with contents
/// "data").
fn source() -> Arc<MockFileSystem> {
    let src = Arc::new(MockFileSystem::new(vec![
        "C:\\src\\dir",
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\b.txt",
        "C:\\src\\solo.txt",
    ]));
    src.mark_as_dir(PathBuf::from("C:\\src\\dir"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\dir"),
        vec![
            file_item("C:\\src\\dir\\a.txt", "a.txt"),
            file_item("C:\\src\\dir\\b.txt", "b.txt"),
        ],
    );
    for p in [
        "C:\\src\\dir\\a.txt",
        "C:\\src\\dir\\b.txt",
        "C:\\src\\solo.txt",
    ] {
        src.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    src
}

/// Destination. Only the landings listed in `corrupt` return different contents ("datx") when read
/// back (the mock's writes are not reflected in the read side, so the bytes that reached storage
/// are decided here).
fn dest(corrupt: &[&str]) -> Arc<MockFileSystem> {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    for p in [
        "C:\\dest\\dir\\a.txt",
        "C:\\dest\\dir\\b.txt",
        "C:\\dest\\solo.txt",
    ] {
        let data: &[u8] = if corrupt.contains(&p) {
            b"datx"
        } else {
            b"data"
        };
        dest.set_read_data(PathBuf::from(p), data.to_vec());
    }
    dest
}

fn move_job(src: &Arc<MockFileSystem>, dest: &Arc<MockFileSystem>, verify: bool) -> MoveJob {
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let items = [("C:\\src\\dir", "dir"), ("C:\\src\\solo.txt", "solo.txt")]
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
        verify,
    }
}

struct Ran {
    ok: bool,
    cancelled: bool,
    unfinished: Vec<UnfinishedItem>,
    move_source_retained: bool,
    changed_any: bool,
}

/// Runs one job. If `cancel_on_verify` is true, it cancels at the moment the matching progress
/// arrives.
fn run(job: &MoveJob, cancel_on_verify: bool) -> Ran {
    let cancel = AtomicBool::new(false);
    let progress = |info: ProgressInfo| {
        if cancel_on_verify
            && info.byte_scope == crate::domain::file_system::ByteProgressScope::Verify
        {
            cancel.store(true, Ordering::Relaxed);
        }
    };
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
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
    let unfinished = ctx
        .transfer_report
        .borrow()
        .clone()
        .expect("the transfer job must always write out the listing container")
        .unfinished;
    let move_source_retained = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .is_some_and(|info| info.move_source_retained);
    let changed_any = ctx
        .transfer_undo
        .borrow()
        .as_ref()
        .is_some_and(|info| info.changed_any);
    Ran {
        ok: res.is_ok(),
        cancelled: matches!(res, Err(crate::domain::error::AppError::OperationCancelled)),
        unfinished,
        move_source_retained,
        changed_any,
    }
}

/// The top-level items for which deletion was requested from the source FS (concatenated across
/// calls).
fn deleted(src: &MockFileSystem) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = src
        .get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    out.sort();
    out
}

/// Whether the destination was read back (whether matching ran).
fn read_back(dest: &MockFileSystem) -> bool {
    dest.get_calls()
        .iter()
        .any(|c| matches!(c, CallLog::OpenRead(_)))
}

/// If a standalone file's destination is corrupt, its source is not deleted. A folder that matched
/// is deleted.
///
/// Fails under a mutation that does not narrow deletion by the matching result (deleting everything
/// that could be carried, as before). The listing carries a "mismatch" row, and the fact that the
/// source remained is also marked in the Undo material (it is not recorded as a reversible Move).
#[test]
fn move_verify_mismatch_keeps_the_source() {
    let src = source();
    let dest = dest(&["C:\\dest\\solo.txt"]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&src), vec![PathBuf::from("C:\\src\\dir")]);
    let rows: Vec<(PathBuf, UnfinishedKind)> = ran
        .unfinished
        .iter()
        .map(|u| (u.src.clone(), u.kind.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![(
            PathBuf::from("C:\\src\\solo.txt"),
            UnfinishedKind::VerifyMismatch
        )]
    );
    assert!(
        ran.move_source_retained,
        "the source was kept, yet it could be recorded as a reversible Move"
    );
}

/// If everything matches, all the sources are deleted just as in a move so far, and the listing is
/// empty.
#[test]
fn move_verify_match_deletes_the_source() {
    let src = source();
    let dest = dest(&[]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert!(
        read_back(&dest),
        "verification is ON but no matching was done"
    );
    assert_eq!(
        deleted(&src),
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt")
        ]
    );
    assert!(ran.unfinished.is_empty(), "{:?}", ran.unfinished);
    assert!(!ran.move_source_retained);
}

/// If even one child of a folder mismatches, the folder's source is kept along with its matching
/// siblings.
///
/// Deletion is per top-level item, so under a mutation that looks at problem rows only per file
/// (not tying a child's mismatch to its top-level item), the folder containing the corrupt child is
/// deleted.
#[test]
fn move_verify_keeps_the_whole_folder_when_one_child_mismatches() {
    let src = source();
    let dest = dest(&["C:\\dest\\dir\\b.txt"]);
    let ran = run(&move_job(&src, &dest, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&src), vec![PathBuf::from("C:\\src\\solo.txt")]);
    assert_eq!(ran.unfinished.len(), 1, "{:?}", ran.unfinished);
    assert_eq!(ran.unfinished[0].src, PathBuf::from("C:\\src\\dir\\b.txt"));
    assert_eq!(ran.unfinished[0].top_src, PathBuf::from("C:\\src\\dir"));
    assert!(ran.move_source_retained);
}

/// If canceled midway through matching, not a single source of an item whose matching has not
/// finished is deleted.
///
/// Under a mutation that reads cancellation as "no problem" (not looking at `verified`), sources
/// that were not matched get deleted.
#[test]
fn move_verify_cancelled_keeps_unverified_sources() {
    let src = source();
    let dest = dest(&[]);
    let ran = run(&move_job(&src, &dest, true), true);

    assert!(ran.cancelled);
    assert!(deleted(&src).is_empty(), "{:?}", deleted(&src));
    assert!(ran.move_source_retained);
}

/// A move with verification OFF is as before: it does not read the destination back and deletes all
/// the sources even if corrupt.
#[test]
fn move_without_verify_is_unchanged() {
    let src = source();
    let dest = dest(&["C:\\dest\\solo.txt"]);
    let ran = run(&move_job(&src, &dest, false), false);

    assert!(ran.ok);
    assert!(
        !read_back(&dest),
        "the destination was read although verification is off"
    );
    assert_eq!(
        deleted(&src),
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt")
        ]
    );
    assert!(ran.unfinished.is_empty());
}

fn issue(src: &str, top: &str) -> UnfinishedItem {
    UnfinishedItem {
        src: PathBuf::from(src),
        name: String::new(),
        top_src: PathBuf::from(top),
        rel_dir: Vec::new(),
        kind: UnfinishedKind::VerifyMismatch,
        landed_name: None,
    }
}

/// A problem row is tied to its top-level item by `top_src` (not by path containment).
///
/// On flat-id kinds the child `gdrive://CHILD` does not appear under the parent
/// `gdrive://PARENT`, so a mutation that searches by containment of `src` leans toward deleting the
/// folder.
#[test]
fn sources_cleared_by_verify_ties_rows_by_top_src() {
    let copied = vec![
        PathBuf::from("gdrive://PARENT"),
        PathBuf::from("gdrive://SOLO"),
    ];
    let (clear, keep) = super::super::jobs::sources_cleared_by_verify_for_test(
        copied,
        &[issue("gdrive://CHILD", "gdrive://PARENT")],
        true,
    );
    assert_eq!(clear, vec![PathBuf::from("gdrive://SOLO")]);
    assert_eq!(keep, vec![PathBuf::from("gdrive://PARENT")]);
}

/// If matching has not finished, everything is kept.
#[test]
fn sources_cleared_by_verify_keeps_everything_when_unverified() {
    let copied = vec![PathBuf::from("C:\\a"), PathBuf::from("C:\\b")];
    let (clear, keep) =
        super::super::jobs::sources_cleared_by_verify_for_test(copied.clone(), &[], false);
    assert!(clear.is_empty());
    assert_eq!(keep, copied);
}

/// The native transfer arm (source and destination are the same instance). `C:\src\{a,b}.txt` to
/// `C:\dest`. `rewrites` is whether it crosses volumes, and `corrupt` is the landings that return
/// different contents when read back.
fn native_fs(rewrites: bool, reports_pairs: bool, corrupt: &[&str]) -> Arc<MockFileSystem> {
    // Returns the landings (equivalent to capturing a shell transfer on the local FS). Without it,
    // the number of items that "arrived" would be 0.
    let fs = Arc::new(
        MockFileSystem::new(vec!["C:\\src\\a.txt", "C:\\src\\b.txt", "C:\\dest"])
            .capture_transfer_dests(),
    );
    *fs.native_move_rewrites.lock().unwrap() = rewrites;
    *fs.reports_verify_pairs.lock().unwrap() = reports_pairs;
    for p in ["C:\\src\\a.txt", "C:\\src\\b.txt"] {
        fs.set_read_data(PathBuf::from(p), b"data".to_vec());
    }
    for p in ["C:\\dest\\a.txt", "C:\\dest\\b.txt"] {
        let data: &[u8] = if corrupt.contains(&p) {
            b"datx"
        } else {
            b"data"
        };
        fs.set_read_data(PathBuf::from(p), data.to_vec());
    }
    fs
}

fn native_move_job(fs: &Arc<MockFileSystem>, verify: bool) -> MoveJob {
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let items = [("C:\\src\\a.txt", "a.txt"), ("C:\\src\\b.txt", "b.txt")]
        .into_iter()
        .map(|(path, name)| TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs: fs_dyn.clone(),
            rel_dir: Vec::new(),
        })
        .collect();
    MoveJob {
        probe_sources: Vec::new(),
        items,
        dest: PathBuf::from("C:\\dest"),
        dest_fs: fs_dyn,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify,
    }
}

/// `(whether a copy was requested, whether a move was requested)`.
fn native_calls(fs: &MockFileSystem) -> (bool, bool) {
    let calls = fs.get_calls();
    (
        calls.iter().any(|c| matches!(c, CallLog::CopyItems(..))),
        calls.iter().any(|c| matches!(c, CallLog::MoveItems(..))),
    )
}

/// When a native move across volumes is done with verification, it is not passed to the shell's
/// move but split into "copy → match → delete only the sources that matched".
///
/// Under a mutation that does not split (passes to `move_items`), the source is deleted before
/// matching and the mismatched `b.txt` is deleted too.
#[test]
fn rewriting_native_move_routes_through_copy_verify_delete() {
    let fs = native_fs(true, true, &["C:\\dest\\b.txt"]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(
        native_calls(&fs),
        (true, false),
        "was not split into a copy"
    );
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    let rows: Vec<(PathBuf, UnfinishedKind)> = ran
        .unfinished
        .iter()
        .map(|u| (u.src.clone(), u.kind.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![(
            PathBuf::from("C:\\src\\b.txt"),
            UnfinishedKind::VerifyMismatch
        )]
    );
    assert!(ran.move_source_retained);
}

/// A move within the same volume does not rewrite the contents, so even with verification it stays
/// the shell's move (no matching).
#[test]
fn native_move_within_a_volume_is_not_verified() {
    let fs = native_fs(false, true, &["C:\\dest\\b.txt"]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(native_calls(&fs), (false, true));
    assert!(
        !read_back(&fs),
        "matched although it is only a re-attachment"
    );
}

/// With verification OFF, even across volumes it is passed to the shell's move as before.
#[test]
fn rewriting_native_move_without_verify_is_unchanged() {
    let fs = native_fs(true, true, &[]);
    let ran = run(&native_move_job(&fs, false), false);

    assert!(ran.ok);
    assert_eq!(native_calls(&fs), (false, true));
    assert!(
        deleted(&fs).is_empty(),
        "deleted by itself instead of leaving it to the shell's move"
    );
}

/// If the pairs could not be noted, matching is impossible — everything is treated as "unverified"
/// and the sources are kept (the safe side).
///
/// Under a mutation that reads `None` as "no problem", sources that were not matched get deleted.
#[test]
fn rewriting_native_move_without_pairs_keeps_every_source() {
    let fs = native_fs(true, false, &[]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert!(deleted(&fs).is_empty(), "{:?}", deleted(&fs));
    assert_eq!(ran.unfinished.len(), 2, "{:?}", ran.unfinished);
    assert!(
        ran.unfinished
            .iter()
            .all(|u| u.kind == UnfinishedKind::NotVerified)
    );
    assert!(ran.move_source_retained);
}

/// A vertex that the shell's copy reported per item as "not carried" (a skipped child of a folder
/// and the like) does not have its source deleted even if matching passes.
///
/// Under a mutation that does not narrow by the not-carried rows, the source of a folder with a
/// skipped child gets deleted (the skipped child is not in the destination, so it is lost together
/// with the source).
#[test]
fn rewriting_native_move_keeps_a_top_with_an_untransferred_child() {
    let fs = native_fs(true, true, &[]);
    fs.copy_unfinished.lock().unwrap().push(UnfinishedItem {
        src: PathBuf::from("C:\\src\\b.txt\\child"),
        name: "child".into(),
        top_src: PathBuf::from("C:\\src\\b.txt"),
        rel_dir: vec!["b.txt".into()],
        kind: UnfinishedKind::Skipped,
        landed_name: None,
    });
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    assert!(ran.move_source_retained);
}

/// A vertex that appears in neither the landings nor the not-carried rows (unattended mode
/// descended into a same-named folder at the destination) is marked as having kept its source and
/// shown in the listing (PR#2621 self-review).
///
/// Under a mutation that looks only at the vertices that arrived, the source remains entirely yet
/// the job ends as "success, no listing".
#[test]
fn rewriting_native_move_reports_a_descended_top() {
    let fs = native_fs(true, true, &[]);
    *fs.copy_dests_override.lock().unwrap() = Some(vec![
        crate::domain::file_system::TransferDest {
            src: PathBuf::from("C:\\src\\a.txt"),
            dest: PathBuf::from("C:\\dest\\a.txt"),
            overwrote: false,
        },
        crate::domain::file_system::TransferDest {
            src: PathBuf::from("C:\\src\\b.txt\\child"),
            dest: PathBuf::from("C:\\dest\\b.txt\\child"),
            overwrote: false,
        },
    ]);
    let ran = run(&native_move_job(&fs, true), false);

    assert!(ran.ok);
    assert_eq!(deleted(&fs), vec![PathBuf::from("C:\\src\\a.txt")]);
    assert!(
        ran.unfinished.iter().any(
            |u| u.src.as_path() == std::path::Path::new("C:\\src\\b.txt")
                && u.kind == UnfinishedKind::NotVerified
        ),
        "{:?}",
        ran.unfinished
    );
    assert!(ran.move_source_retained);
}

/// If the shell's copy fails, not a single item is deleted and the job returns with a failure.
#[test]
fn rewriting_native_move_copy_failure_deletes_nothing() {
    let fs = native_fs(true, true, &[]);
    fs.set_error(PathBuf::from("C:\\src\\b.txt"), "boom".into());
    let ran = run(&native_move_job(&fs, true), false);

    assert!(!ran.ok);
    assert!(deleted(&fs).is_empty(), "{:?}", deleted(&fs));
}

/// A streaming move matches **per group** and then deletes. Even if the transfer of a later group
/// fails, the matched sources of the earlier group have already been deleted.
///
/// Under a mutation that moves matching and deletion outside the loop (after all groups), the `?`
/// on group 2's failure leaves no chance to delete group 1's sources.
#[test]
fn streaming_move_verifies_and_deletes_per_group() {
    let src1 = Arc::new(MockFileSystem::new(vec!["C:\\s1\\a.txt"]));
    src1.set_read_data(PathBuf::from("C:\\s1\\a.txt"), b"data".to_vec());
    let src2 = Arc::new(MockFileSystem::new(vec!["C:\\s2\\b.txt"]));
    src2.get_item_errors
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\s2\\b.txt"), "boom".into());
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));
    dest.set_read_data(PathBuf::from("C:\\dest\\a.txt"), b"data".to_vec());

    let source = |path: &str, name: &str, fs: &Arc<MockFileSystem>| {
        let fs: Arc<dyn FileSystem> = fs.clone();
        TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: PathBuf::from(path),
            name: name.to_string(),
            fs,
            rel_dir: Vec::new(),
        }
    };
    let dest_fs: Arc<dyn FileSystem> = dest.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        items: vec![
            source("C:\\s1\\a.txt", "a.txt", &src1),
            source("C:\\s2\\b.txt", "b.txt", &src2),
        ],
        dest: PathBuf::from("C:\\dest"),
        dest_fs,
        hwnd: None,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        verify: true,
    };
    let ran = run(&job, false);

    assert!(!ran.ok, "group 2's failure was not propagated");
    assert!(read_back(&dest), "group 1 was not matched");
    assert_eq!(deleted(&src1), vec![PathBuf::from("C:\\s1\\a.txt")]);
    assert!(deleted(&src2).is_empty(), "{:?}", deleted(&src2));
}

/// Two empty folders are merged and a file that is gone fails, so the shell reports no destination
/// (#3388). Merging them changes the disk all the same, and the history has to learn of it.
///
/// Fails when: the folders created and removed by the transfer itself are not passed on as a change,
/// or a failure that changed nothing is.
#[test]
fn a_failed_move_that_merged_empty_folders_counts_as_a_change() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    for with_folders in [true, false] {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let at = |rel: &str| temp.path().join(rel);
        for dir in [r"x\box", r"y\box", "d"] {
            std::fs::create_dir_all(at(dir)).expect("folder");
        }
        let fs: Arc<dyn FileSystem> =
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new());
        let mut paths = vec![at("gone.txt")];
        if with_folders {
            paths.extend([at(r"x\box"), at(r"y\box")]);
        }
        let job = MoveJob {
            probe_sources: Vec::new(),
            items: TransferSource::all_from(paths, Vec::new(), &fs),
            dest: at("d"),
            dest_fs: fs,
            hwnd: None,
            acl: Default::default(),
            preserve_dir_timestamps: false,
            unattended: Some(crate::domain::job_ui::UnattendedPolicy::Overwrite),
            timestamp_tolerance: Default::default(),
            verify: false,
        };
        let ran = run(&job, false);
        assert!(!ran.ok);
        assert_eq!(at(r"d\box").exists(), with_folders);
        assert_eq!(at(r"x\box").exists(), !with_folders);
        assert_eq!(ran.changed_any, with_folders);
    }
}
