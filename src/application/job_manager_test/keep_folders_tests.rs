//! Verification of hierarchy-preserving copy / move (#1645).
//!
//! A transfer has only one destination, so the hierarchy-preserving copy is realized by adding
//! the **relative hierarchy of each item** ([`TransferSource::rel_dir`]) to the job layer's
//! grouping. What is checked here is two things — "where the items were carried" and "how many
//! intermediate folders were created" — and both can be judged mechanically from the mock FS's
//! [`CallLog`].
//!
//! The **content** of the relative hierarchy (copying the location the list carried) is the
//! responsibility of the presentation side, so it is not covered here.

use super::super::jobs::{distinct_src_fs_count, ensure_dest_subdir, group_transfer_items};
use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferUndoInfo};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, RelativeLocation, TransferSource};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn mock_fs() -> Arc<dyn FileSystem> {
    Arc::new(MockFileSystem::new(vec![]))
}

/// The location the list carried. Written with the local search separator (`\`). An empty string
/// means "no location".
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

/// Builds, from `(path, relative hierarchy)` pairs, a list of transfer items that are all on the
/// same FS.
fn srcs(items: &[(&str, &str)], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
    items
        .iter()
        .map(|(path, joined)| {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: PathBuf::from(path),
                name,
                fs: fs.clone(),
                rel_dir: Vec::new(),
            }
            .with_rel_dir(rel(joined).as_ref())
        })
        .collect()
}

/// Runs one job (progress is a no-op, no cancellation, and overwrite always answers
/// "Overwrite").
fn run_job(job: impl FileJob) -> Result<(), AppError> {
    run_job_capture(job).0
}

/// Runs the job and returns both the result and the captured `transfer_undo` (#560).
fn run_job_capture(job: impl FileJob) -> (Result<(), AppError>, Option<TransferUndoInfo>) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let ctx = JobContext {
        job_id: crate::application::job_manager::JobId::from_raw(0),
        progress: &progress,
        cancellation_token: &cancel,
        ui: &ui as &dyn JobUiDelegate,
        archive_password: None,
        transfer_undo: std::cell::RefCell::new(None),
        transfer_report: std::cell::RefCell::new(None),
    };
    let res = job.execute(&ctx);
    let undo = ctx.transfer_undo.borrow_mut().take();
    (res, undo)
}

/// The paths of the `CreateDir` calls recorded on `fs` (in creation order).
fn created_dirs(fs: &MockFileSystem) -> Vec<PathBuf> {
    fs.calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(p, n)),
            _ => None,
        })
        .collect()
}

/// The `(source path list, destination)` pairs of the `CopyItems` calls recorded on `fs`.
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

/// The `(source path list, destination)` pairs of the `MoveItems` calls recorded on `fs`.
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

// ---- Building the relative hierarchy (TransferSource::with_rel_dir) ----

/// The segments of the location become the subfolders of the destination as they are.
#[test]
fn rel_dir_comes_from_the_location_segments() {
    let fs = mock_fs();
    assert_eq!(
        srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs)[0].rel_dir,
        vec!["src", "a"]
    );
}

/// An item without a location (a regular folder, `pinned://`, the tree) goes directly under the
/// destination.
#[test]
fn rel_dir_is_empty_without_a_location() {
    let fs = mock_fs();
    assert!(srcs(&[("C:\\proj\\x.rs", "")], &fs)[0].rel_dir.is_empty());
}

/// If even one segment cannot be a real name at the destination, **the whole location is
/// dropped** (falling back to directly under the destination).
///
/// **A name that contains the separator is dropped here too** (#1645 review). Google Drive
/// allows `/` in a folder name, so a single folder `2024/Q1` can appear in a location — splitting
/// it into two levels would **write to a place different from the original hierarchy**. Rather
/// than shaping it halfway, falling back to the conventional placement and leaving the same-name
/// collision to the overwrite confirmation is the safer side.
///
/// **Pass the segments one at a time** (the `RelativeLocation::new` route). Building them with
/// `from_joined` here would make the test make the same mix-up as the code under test, and it
/// could not create a name that contains the separator.
#[test]
fn rel_dir_is_dropped_when_a_segment_is_not_a_plain_name() {
    let fs = mock_fs();
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("points at the parent folder itself", vec![".."]),
        ("climbs back up midway", vec!["src", "..", ".."]),
        ("alternate data stream", vec!["a:b"]),
        ("name contains / (Google Drive)", vec!["2024/Q1"]),
        ("name contains \\", vec!["a\\b"]),
    ];
    for (why, segments) in cases {
        let location = RelativeLocation::new(segments.iter().map(|s| Arc::from(*s)).collect(), '/')
            .expect("non-empty location");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_rel_dir(Some(&location));
        assert!(
            source.rel_dir.is_empty(),
            "{why}: location {segments:?} cannot be a folder name at the destination, so it should fall back to directly under it"
        );
    }
}

// ---- Grouping ----

/// Groups are cut by `(source FS, relative hierarchy)`. Items with the same location are bundled
/// into one group, and the order of appearance is preserved.
#[test]
fn groups_split_by_rel_dir_and_keep_first_appearance_order() {
    let fs = mock_fs();
    let items = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\y.rs", ""),
            ("C:\\proj\\src\\a\\z.rs", "src\\a"),
            ("C:\\proj\\src\\b\\w.rs", "src\\b"),
        ],
        &fs,
    );
    let groups = group_transfer_items(&items);
    let shape: Vec<(Vec<String>, usize)> = groups
        .iter()
        .map(|g| (g.rel_dir.clone(), g.items.len()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (vec!["src".to_string(), "a".to_string()], 2),
            (Vec::new(), 1),
            (vec!["src".to_string(), "b".to_string()], 1),
        ]
    );
}

/// The reversibility decision counts **the number of distinct source FSs, not the number of
/// groups** (#1645).
///
/// If it counted groups, a transfer that completes within a single FS would be treated as
/// "spanning multiple FSs" merely because it has a relative hierarchy, and would silently drop
/// out of the Undo targets.
#[test]
fn distinct_src_fs_count_ignores_the_rel_dir_split() {
    let one = mock_fs();
    let other = mock_fs();
    let single_fs = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\src\\b\\y.rs", "src\\b"),
        ],
        &one,
    );
    assert_eq!(group_transfer_items(&single_fs).len(), 2);
    assert_eq!(distinct_src_fs_count(&group_transfer_items(&single_fs)), 1);

    let mut mixed = single_fs;
    mixed.extend(srcs(&[("C:\\other\\z.rs", "src\\a")], &other));
    assert_eq!(distinct_src_fs_count(&group_transfer_items(&mixed)), 2);
}

// ---- Creating intermediate folders ----

/// Only **the actual number of locations** is created. The common prefix (`src`) is created
/// just once, and the cache works however many times the same location appears. Creating an
/// intermediate folder is slow on the cloud as well (#445).
#[test]
fn ensure_dest_subdir_creates_each_prefix_once() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let base = Path::new("D:\\out");
    let mut cache: HashMap<Vec<String>, PathBuf> = HashMap::new();
    let a = vec!["src".to_string(), "a".to_string()];
    let b = vec!["src".to_string(), "b".to_string()];

    let first = ensure_dest_subdir(fs.as_ref(), base, &a, &mut cache).expect("should be created");
    let again = ensure_dest_subdir(fs.as_ref(), base, &a, &mut cache).expect("should be created");
    let second = ensure_dest_subdir(fs.as_ref(), base, &b, &mut cache).expect("should be created");

    assert_eq!(first, PathBuf::from("D:\\out\\src\\a"));
    assert_eq!(again, first);
    assert_eq!(second, PathBuf::from("D:\\out\\src\\b"));
    assert_eq!(
        created_dirs(&fs),
        vec![
            PathBuf::from("D:\\out\\src"),
            PathBuf::from("D:\\out\\src\\a"),
            PathBuf::from("D:\\out\\src\\b"),
        ],
        "the common prefix only once; the second time for the same location does not hit the API"
    );
}

/// An empty relative hierarchy gives the destination itself. The API is never called (the cost
/// of the conventional route does not change).
#[test]
fn ensure_dest_subdir_is_a_no_op_without_a_rel_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let mut cache = HashMap::new();
    let dest = ensure_dest_subdir(fs.as_ref(), Path::new("D:\\out"), &[], &mut cache)
        .expect("should return the destination as is");
    assert_eq!(dest, PathBuf::from("D:\\out"));
    assert!(created_dirs(&fs).is_empty());
    assert!(cache.is_empty());
}

// ---- The whole job ----

/// A copy carries items to a subfolder per location. The purpose of this Issue is that **two
/// same-named files from different folders do not end up side by side in the same destination**,
/// so this checks that the destination is split per location.
#[test]
fn copy_places_items_under_their_own_location() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\src\\b\\x.rs", "src\\b"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\b\\x.rs")],
                PathBuf::from("D:\\out\\src\\b")
            ),
        ]
    );
}

/// In a selection that mixes items with and without a location, the ones without go directly
/// under the destination.
#[test]
fn copy_places_items_without_a_location_directly_under_the_destination() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\readme.md", ""),
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![
            (
                vec![PathBuf::from("C:\\proj\\readme.md")],
                PathBuf::from("D:\\out")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
        ]
    );
    assert_eq!(
        created_dirs(&fs),
        vec![
            PathBuf::from("D:\\out\\src"),
            PathBuf::from("D:\\out\\src\\a")
        ],
        "no extra folder is created for the side without a location"
    );
}

/// A move carries items by the same rule (Copy and Move do not decide the placement differently).
#[test]
fn move_places_items_under_their_own_location() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\src\\b\\x.rs", "src\\b"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
    };
    run_job(job).expect("the move should succeed");

    assert_eq!(
        moved(&fs),
        vec![
            (
                vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
                PathBuf::from("D:\\out\\src\\a")
            ),
            (
                vec![PathBuf::from("C:\\proj\\src\\b\\x.rs")],
                PathBuf::from("D:\\out\\src\\b")
            ),
        ]
    );
}

/// A move puts the intermediate folders it verified / created under the destination into the
/// results, keyed by each prefix (#2784). The reader is the tag re-attachment of the move's Undo
/// (it looks up the new ID of a folder re-created on an ID-based FS).
///
/// Fails when: nothing is put into the results / only the leaf is put and the intermediate
/// prefix (`["src"]`) is not / the value is not the path of the folder actually created.
#[test]
fn move_reports_ensured_dirs() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\src\\b\\x.rs", "src\\b"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
    };
    let (res, undo) = run_job_capture(job);
    res.expect("the move should succeed");

    let undo = undo.expect("the transfer should leave Undo information");
    let seg = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let expected: HashMap<Vec<String>, PathBuf> = [
        (seg(&["src"]), PathBuf::from("D:\\out\\src")),
        (seg(&["src", "a"]), PathBuf::from("D:\\out\\src\\a")),
        (seg(&["src", "b"]), PathBuf::from("D:\\out\\src\\b")),
    ]
    .into();
    assert_eq!(
        undo.ensured_dirs, expected,
        "for each prefix, the path of the folder created is recorded"
    );
}

/// Even when split by relative hierarchy, the groups complete within a single FS, so **the
/// transfer stays reversible** (#1645).
///
/// With an implementation that counts "did it span multiple FSs" by the number of groups, a
/// hierarchy-preserving copy would always be irreversible, and the `Z` (Undo) right after it
/// would cancel the previous, unrelated operation. The captured destinations point at the
/// per-location subfolders, and the reverse operation only has to delete those.
#[test]
fn a_rel_dir_split_stays_reversible_within_one_filesystem() {
    let fs = Arc::new(MockFileSystem::new(vec![]).capture_transfer_dests());
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(
            &[
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\src\\b\\x.rs", "src\\b"),
            ],
            &fs_dyn,
        ),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    let (res, undo) = run_job_capture(job);
    res.expect("the copy should succeed");

    let undo = undo.expect("the transfer should leave Undo information");
    assert!(
        undo.clean,
        "a transfer that completes within one FS is reversible even when split per location"
    );
    assert_eq!(
        undo.items,
        vec![
            (
                PathBuf::from("C:\\proj\\src\\a\\x.rs"),
                PathBuf::from("D:\\out\\src\\a\\x.rs")
            ),
            (
                PathBuf::from("C:\\proj\\src\\b\\x.rs"),
                PathBuf::from("D:\\out\\src\\b\\x.rs")
            ),
        ],
        "the reverse operation targets inside the per-location subfolders"
    );
}

/// If the source FSs really are two, it is irreversible as before (the rule of #560 has not
/// changed).
#[test]
fn a_transfer_across_two_filesystems_stays_irreversible() {
    let one = Arc::new(MockFileSystem::new(vec![]).capture_transfer_dests());
    // The other FS goes through the streaming route (`cross_fs_copy_items`), so make it read the
    // content.
    let other = Arc::new(MockFileSystem::new(vec!["C:\\other\\y.rs"]).capture_transfer_dests());
    other
        .read_data
        .lock()
        .unwrap()
        .insert(PathBuf::from("C:\\other\\y.rs"), b"y".to_vec());
    let one_dyn: Arc<dyn FileSystem> = one.clone();
    let other_dyn: Arc<dyn FileSystem> = other;
    let mut items = srcs(&[("C:\\proj\\x.rs", "src\\a")], &one_dyn);
    items.extend(srcs(&[("C:\\other\\y.rs", "src\\a")], &other_dyn));
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: one_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    let (res, undo) = run_job_capture(job);
    res.expect("the copy should succeed");
    assert!(
        !undo
            .expect("the transfer should leave Undo information")
            .clean,
        "a transfer whose sources span two FSs does not complete within one FS"
    );
}

/// A conventional call (no relative hierarchy) stays one transfer per group. No intermediate
/// folder is created either.
#[test]
fn transfer_without_rel_dirs_is_unchanged() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\a.txt", ""), ("C:\\proj\\b.txt", "")], &fs_dyn),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("the copy should succeed");

    assert_eq!(
        copied(&fs),
        vec![(
            vec![
                PathBuf::from("C:\\proj\\a.txt"),
                PathBuf::from("C:\\proj\\b.txt")
            ],
            PathBuf::from("D:\\out")
        )]
    );
    assert!(created_dirs(&fs).is_empty());
}
