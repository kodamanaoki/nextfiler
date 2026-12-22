//! Verification of flatten copy / flatten move (#1479).
//!
//! This is the **opposite direction** of the hierarchy-preserving copy (#1645,
//! [`keep_folders_tests`]) — the collection is the same, but instead of cutting the location into
//! subfolders it **folds the location into the head of the name**. What is checked is therefore
//! paired as well:
//!
//! - Building the name ([`TransferSource::with_flattened_name`]) — the boundary between folding
//!   and not folding.
//! - Grouping **does not split** (`rel_dir` is not used, so there is exactly one destination).
//! - The **destination name reaches** the FS boundary. Without checking this, a breakage where
//!   only the side that builds the name is correct and nobody uses it goes unnoticed.
//!
//! [`keep_folders_tests`]: super::keep_folders_tests

use super::super::jobs::group_transfer_items;
use super::super::{CopyJob, FileJob, JobContext, MoveJob, TransferUndoInfo};
use crate::domain::error::AppError;
use crate::domain::file_system::{FileSystem, ProgressInfo, RelativeLocation, TransferSource};
use crate::domain::job_ui::{JobUiDelegate, OverwriteChoice};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// The default separator (`_`). How a setting is interpreted is checked on the `domain::config`
/// side.
const SEP: char = crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR;

fn mock_fs() -> Arc<dyn FileSystem> {
    Arc::new(MockFileSystem::new(vec![]))
}

/// The location the list carried. Written with the local search separator (`\`). An empty string
/// means "no location".
fn rel(joined: &str) -> Option<RelativeLocation> {
    RelativeLocation::from_joined(joined, '\\')
}

/// Builds, from `(path, location)` pairs, the item list for a **flatten copy** in which every
/// item is on the same FS.
fn srcs(items: &[(&str, &str)], fs: &Arc<dyn FileSystem>) -> Vec<TransferSource> {
    items
        .iter()
        .map(|(path, joined)| {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            TransferSource::all_from(vec![PathBuf::from(path)], vec![name.clone()], fs)
                .remove(0)
                .with_flattened_name(rel(joined).as_ref(), &name, SEP)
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
    let (res, undo, _) = run_job_with(job, OverwriteChoice::Overwrite);
    (res, undo)
}

/// Runs the job with the given overwrite choice and returns the results and the list (#1904)
/// as well.
fn run_job_with(
    job: impl FileJob,
    choice: OverwriteChoice,
) -> (
    Result<(), AppError>,
    Option<TransferUndoInfo>,
    Option<crate::application::job_manager::TransferReport>,
) {
    let progress = |_: ProgressInfo| {};
    let cancel = AtomicBool::new(false);
    let ui = FixedChoiceDelegate(choice);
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
    let report = ctx.transfer_report.borrow_mut().take();
    (res, undo, report)
}

/// The destination names `fs` received in transfers (one list per call).
fn dest_names(fs: &MockFileSystem) -> Vec<Vec<Option<String>>> {
    fs.transfer_dest_names.lock().unwrap().clone()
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

// ---- Building the name (TransferSource::with_flattened_name) ----

/// The segments of the location are joined with the separator and put at the head of the name.
#[test]
fn the_location_segments_are_folded_into_the_name() {
    let fs = mock_fs();
    assert_eq!(
        srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs)[0].dest_name,
        Some("src_a_x.rs".to_string())
    );
}

/// An item without a location (a regular folder, `pinned://`, the tree) keeps **the name it has
/// at the source**.
///
/// This fixes the specification that running a flatten copy on a regular folder listing gives
/// the same result as a plain copy.
#[test]
fn the_name_is_untouched_without_a_location() {
    let fs = mock_fs();
    assert_eq!(srcs(&[("C:\\proj\\x.rs", "")], &fs)[0].dest_name, None);
}

/// The separator can be replaced (setting `file_operations.flatten_separator`, #1479).
#[test]
fn the_separator_is_configurable() {
    let fs = mock_fs();
    let source = TransferSource::all_from(
        vec![PathBuf::from("C:\\proj\\src\\a\\x.rs")],
        vec!["x.rs".to_string()],
        &fs,
    )
    .remove(0)
    .with_flattened_name(rel("src\\a").as_ref(), "x.rs", '-');
    assert_eq!(source.dest_name, Some("src-a-x.rs".to_string()));
}

/// **An absolute location is never folded** (#1772). The location of the tag aggregation
/// (`tag://{id}`) has no origin, so a drive letter or a server URL would end up at the head of
/// the name.
///
/// The decision rests on whether [`RelativeLocation::root`] is present, and **does not rely on
/// "`C:` not being a real name"** — once `root` is moved out of the segments, what remains
/// passes as the real names `work` / `docs` (#1757: "if a guard worked by accident, that
/// accident disappears the moment its shape changes").
#[test]
fn an_absolute_location_is_never_folded() {
    let fs = mock_fs();
    let cases: Vec<(&str, &str, Vec<&str>)> = vec![
        ("drive root", "C:\\", vec!["work", "docs"]),
        (
            "root of a server (a connection file system, SFTP)",
            "sftp://alice@example.com:22/",
            vec!["home"],
        ),
        ("directly under the root (no segments)", "C:\\", Vec::new()),
    ];
    for (why, root, segments) in cases {
        let location = RelativeLocation::absolute(
            root,
            segments.iter().map(|s| Arc::from(*s)).collect(),
            '\\',
        )
        .expect("non-empty location");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\work\\docs\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), "x.rs", SEP);
        assert_eq!(
            source.dest_name, None,
            "{why}: folding an absolute location into the destination name is meaningless"
        );
    }
}

/// If the folded name **would not be a real name at the destination**, the source name is kept.
///
/// **Pass the segments one at a time** (the `RelativeLocation::new` route). Building them with
/// `from_joined` here would make the test make the same mix-up as the code under test, and it
/// could not create a name that contains the separator — Google Drive allows `/` in a folder
/// name, so a single folder `2024/Q1` can appear in a location.
#[test]
fn a_name_that_would_not_be_a_plain_name_is_left_alone() {
    let fs = mock_fs();
    let cases: Vec<(&str, Vec<&str>, char)> = vec![
        ("name contains / (Google Drive)", vec!["2024/Q1"], SEP),
        ("name contains \\", vec!["a\\b"], SEP),
        ("alternate data stream", vec!["a:b"], SEP),
        ("separator character itself unusable", vec!["src"], '/'),
    ];
    for (why, segments, separator) in cases {
        let location = RelativeLocation::new(segments.iter().map(|s| Arc::from(*s)).collect(), '|')
            .expect("non-empty location");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), "x.rs", separator);
        assert_eq!(
            source.dest_name, None,
            "{why}: folding would give a name unusable at the destination, so it should fall back to the source name"
        );
    }
}

/// **Passing `is_plain_child_name` is not enough** (review P2).
///
/// The segments of a location are real names on the enumerated FS, and Google Drive allows `*`
/// and `?` in a folder name. That function rejects only empty, `.`, `..`, `/` `\` and `:`, so
/// `a*b_x.txt` would be handed over as a "validated destination name" and a flatten copy to
/// local would fail the transfer at the new name — the rule "if it would not be a real name,
/// keep the source name" holds only once this spelling is among the rejected conditions.
///
/// The length is checked in the same frame. A name over 255 UTF-16 units is rejected by every
/// destination, so it is not created.
#[test]
fn a_name_windows_would_reject_is_left_alone_too() {
    let fs = mock_fs();
    let long = "x".repeat(300);
    let cases: Vec<(&str, String, &str)> = vec![
        ("wildcard *", "a*b".to_string(), "x.rs"),
        ("wildcard ?", "a?b".to_string(), "x.rs"),
        ("quote", "a\"b".to_string(), "x.rs"),
        ("< >", "a<b>c".to_string(), "x.rs"),
        ("pipe", "a|b".to_string(), "x.rs"),
        ("control character", "a\u{1}b".to_string(), "x.rs"),
        (
            "trailing dot (the normal namespace drops it)",
            "src".to_string(),
            "x.",
        ),
        ("trailing space", "src".to_string(), "x "),
        ("over 255 UTF-16 units", long.clone(), "x.rs"),
    ];
    for (why, segment, name) in cases {
        let location = RelativeLocation::new(vec![Arc::from(segment.as_str())], '\\')
            .expect("non-empty location");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), name, SEP);
        assert_eq!(
            source.dest_name, None,
            "{why}: a name the destination rejects must not be created; fall back to the source name"
        );
    }

    // **Control**: with the same shape but a valid spelling, the name is folded. This checks that
    // the above does not pass merely because the result is "always `None`".
    let ok = RelativeLocation::new(vec![Arc::from("a b")], '\\').expect("non-empty location");
    let source = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&ok), "x.rs", SEP);
    assert_eq!(source.dest_name.as_deref(), Some("a b_x.rs"));
}

/// **A `.` separator can produce a reserved device name** (raised again in review P2).
///
/// The claim "a folded name is always 'segment + separator + name', so `CON.txt` cannot arise"
/// does not hold — the separator can be changed in the settings, and `.` is a single character
/// usable in a file name, so it is a valid value. Folding the location `CON` and the name `txt`
/// with `.` yields `CON.txt` as is, and on local `validate_new_file_name` rejects it, i.e. the
/// result is a **transfer failure** instead of a fallback to the original name.
///
/// The decision lives in one place, `file_name::is_reserved_device_name`, shared with the input
/// check of the local FS.
#[test]
fn a_reserved_device_name_is_never_generated() {
    let fs = mock_fs();
    for (segment, name) in [
        ("CON", "txt"),
        ("AUX", "log"),
        ("com1", "dat"),
        ("NUL", "x"),
    ] {
        let location =
            RelativeLocation::new(vec![Arc::from(segment)], '\\').expect("non-empty location");
        let source =
            TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
                .remove(0)
                .with_flattened_name(Some(&location), name, '.');
        assert_eq!(
            source.dest_name, None,
            "{segment}.{name} is a reserved device name, so it must not be created; fall back to the source name"
        );
    }

    // **Control 1**: with the default separator (`_`), the same location does not become a
    // reserved name. Before the first dot, `CON_x.txt` is `CON_x`, which is not a reserved name.
    let location = RelativeLocation::new(vec![Arc::from("CON")], '\\').expect("non-empty location");
    let folded = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&location), "x.txt", SEP);
    assert_eq!(folded.dest_name.as_deref(), Some("CON_x.txt"));

    // **Control 2**: even with a `.` separator, the name is folded if the spelling is not a
    // reserved name.
    let plain = RelativeLocation::new(vec![Arc::from("2024")], '\\').expect("non-empty location");
    let dotted = TransferSource::all_from(vec![PathBuf::from("C:\\proj\\x.rs")], Vec::new(), &fs)
        .remove(0)
        .with_flattened_name(Some(&plain), "x.txt", '.');
    assert_eq!(dotted.dest_name.as_deref(), Some("2024.x.txt"));
}

// ---- Grouping ----

/// A flatten copy **does not split the group**. Even when the locations differ there is only
/// one destination, so everything is bundled into a single transfer.
///
/// The hierarchy-preserving copy (#1645) splits here per location. This is the only difference
/// at the job layer between the two commands, which start from the same collection and differ
/// only in placement.
#[test]
fn flattening_keeps_every_item_in_one_group() {
    let fs = mock_fs();
    let items = srcs(
        &[
            ("C:\\proj\\src\\a\\x.rs", "src\\a"),
            ("C:\\proj\\y.rs", ""),
            ("C:\\proj\\src\\b\\x.rs", "src\\b"),
        ],
        &fs,
    );
    let groups = group_transfer_items(&items);
    assert_eq!(groups.len(), 1, "one destination, so bundle");
    assert!(groups[0].rel_dir.is_empty(), "no subfolder is cut");
    assert_eq!(groups[0].items.len(), 3);
}

// ---- The whole job (does it reach the FS boundary?) ----

/// A copy carries items **directly under the destination** and delivers the folded name all the
/// way to the FS boundary.
///
/// The purpose of this Issue is that two same-named files in different folders (`src\a\x.rs`
/// and `src\b\x.rs`) do not collide when placed side by side in one destination, so this checks
/// that the names that arrived are distinct.
#[test]
fn copy_places_every_item_flat_under_the_destination() {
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
        vec![(
            vec![
                PathBuf::from("C:\\proj\\src\\a\\x.rs"),
                PathBuf::from("C:\\proj\\src\\b\\x.rs"),
            ],
            PathBuf::from("D:\\out"),
        )],
        "one destination, with no subfolder cut"
    );
    assert_eq!(
        dest_names(&fs),
        vec![vec![
            Some("src_a_x.rs".to_string()),
            Some("src_b_x.rs".to_string()),
        ]],
        "the folded name reaches the FS boundary"
    );
}

/// The same goes for a move. **Fixing only the copy and forgetting the move** is the most common
/// omission in a feature that has paired verbs (and the reason `new_name` was added to
/// `move_one` in #1479).
#[test]
fn move_carries_the_folded_name_too() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = MoveJob {
        probe_sources: Vec::new(),
        verify: false,
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs_dyn),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
    };
    run_job(job).expect("the move should succeed");

    assert_eq!(dest_names(&fs), vec![vec![Some("src_a_x.rs".to_string())]]);
}

/// Even when items without a location are mixed in, only those items get `None` (the source
/// name is kept) and the order is preserved.
///
/// The subject here is that **the columns do not shift**. If one shifts, an item is placed
/// under a name the user did not choose.
#[test]
fn items_without_a_location_keep_their_slot_in_the_name_list() {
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
                ("C:\\proj\\y.rs", ""),
                ("C:\\proj\\src\\a\\x.rs", "src\\a"),
                ("C:\\proj\\z.rs", ""),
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
        dest_names(&fs),
        vec![vec![None, Some("src_a_x.rs".to_string()), None]]
    );
}

// ---- Across FSs (streaming route) ----

/// A cross-FS transfer (`cross_fs_copy_items`) also places items under the folded name. **Only
/// the top level is renamed, and the children reached by descent keep the source name** (#1479).
///
/// This is a different route from a native transfer (the same instance); what builds the
/// destination is `placed_name` in `copy_one_item`. The job tests above pass the same Arc of
/// `MockFileSystem` as src / dest, so they always enter the native branch — **this route is not
/// exercised by even one line there**.
///
/// The folder `img` (location `src\a`) is created as `src_a_img`, and the `photo.jpg` under it
/// goes under `src_a_img` with its name unchanged. The file `x.txt` (location `src\b`) is
/// written directly under the destination as `src_b_x.txt`.
#[test]
fn a_cross_fs_copy_renames_only_the_top_level_item() {
    use crate::domain::file_system::{FileItem, FileType};

    let src = Arc::new(MockFileSystem::new(vec![]));
    let img = PathBuf::from("C:\\proj\\src\\a\\img");
    let photo = img.join("photo.jpg");
    src.mark_as_dir(img.clone());
    src.set_directory_listing(
        img.clone(),
        vec![FileItem::new(
            "photo.jpg".to_string(),
            photo.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(photo.clone(), b"p".to_vec());
    let leaf = PathBuf::from("C:\\proj\\src\\b\\x.txt");
    src.set_read_data(leaf.clone(), b"x".to_vec());

    // Using a **separate instance** makes `use_native_transfer` false, so the streaming route is
    // entered.
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let items = vec![
        TransferSource::all_from(vec![img], vec!["img".to_string()], &src_fs)
            .remove(0)
            .with_flattened_name(rel("src\\a").as_ref(), "img", SEP),
        TransferSource::all_from(vec![leaf], vec!["x.txt".to_string()], &src_fs)
            .remove(0)
            .with_flattened_name(rel("src\\b").as_ref(), "x.txt", SEP),
    ];
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items,
        dest: PathBuf::from("D:\\out"),
        dest_fs: dest_fs.clone(),
        hwnd: None,
        verify: false,
    };
    run_job(job).expect("the copy should succeed");

    let calls = dest.calls.lock().unwrap().clone();
    let created: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(parent, name) => {
                Some(crate::domain::fs_boundary_path::join_child(parent, name))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        created,
        vec![PathBuf::from("D:\\out\\src_a_img")],
        "the container is created under the folded name"
    );

    let written: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::OpenWrite(path, _) => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        written,
        vec![
            PathBuf::from("D:\\out\\src_a_img\\photo.jpg"),
            PathBuf::from("D:\\out\\src_b_x.txt"),
        ],
        "names below are unchanged; only the top-level file is written under the folded name"
    );
}

/// The **retry destination of a descendant item listed in the list (#1904) is the name of the
/// folded container** (#1479).
///
/// What `copy_one_item` stacks onto a child is "the name the container goes by at the
/// destination"; even if this is changed back to the source name (`img`), the test above stays
/// green — a retry that lands in a nonexistent folder can only be caught by looking at the
/// list.
#[test]
fn a_skipped_child_records_the_folded_container_as_its_place() {
    use crate::domain::file_system::{FileItem, FileType};

    let src = Arc::new(MockFileSystem::new(vec![]));
    let img = PathBuf::from("C:\\proj\\src\\a\\img");
    let photo = img.join("photo.jpg");
    src.mark_as_dir(img.clone());
    src.set_directory_listing(
        img.clone(),
        vec![FileItem::new(
            "photo.jpg".to_string(),
            photo.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(photo, b"p".to_vec());

    // The destination has a same-named item **under the folded container**, i.e. the child
    // collides.
    let dest = Arc::new(MockFileSystem::new(vec!["D:\\out\\src_a_img\\photo.jpg"]));
    let src_fs: Arc<dyn FileSystem> = src.clone();
    let dest_fs: Arc<dyn FileSystem> = dest.clone();

    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: vec![
            TransferSource::all_from(vec![img.clone()], vec!["img".to_string()], &src_fs)
                .remove(0)
                .with_flattened_name(rel("src\\a").as_ref(), "img", SEP),
        ],
        dest: PathBuf::from("D:\\out"),
        dest_fs,
        hwnd: None,
        verify: false,
    };
    let (result, _, report) = run_job_with(job, OverwriteChoice::Skip);
    result.expect("a skip is not a failure");

    let unfinished = report.expect("the list should be written out").unfinished;
    assert_eq!(unfinished.len(), 1);
    assert_eq!(unfinished[0].name, "photo.jpg", "the name is unchanged");
    assert_eq!(
        unfinished[0].top_src, img,
        "tied to the top level that was submitted"
    );
    assert_eq!(
        unfinished[0].rel_dir,
        vec!["src_a_img".to_string()],
        "the retry landing is the name of the folded container"
    );
}

/// What the Undo material ([`TransferUndoInfo`]) points at is the **destination after folding**
/// (#560 / #1479).
///
/// If it were recorded under the source name, the cancellation would try to delete a file that
/// is not at the destination — or delete an **unrelated file** that happened to exist under the
/// same name.
#[test]
fn the_undo_material_points_at_the_folded_destination() {
    let fs = Arc::new(MockFileSystem {
        capture_transfer_dests: true,
        ..MockFileSystem::new(vec![])
    });
    let fs_dyn: Arc<dyn FileSystem> = fs.clone();
    let job = CopyJob {
        probe_sources: Vec::new(),
        acl: Default::default(),
        preserve_dir_timestamps: false,
        unattended: None,
        timestamp_tolerance: Default::default(),
        items: srcs(&[("C:\\proj\\src\\a\\x.rs", "src\\a")], &fs_dyn),
        dest: PathBuf::from("D:\\out"),
        dest_fs: fs_dyn.clone(),
        hwnd: None,
        verify: false,
    };
    let (result, undo) = run_job_capture(job);
    result.expect("the copy should succeed");

    assert_eq!(
        undo.expect("results should be returned").items,
        vec![(
            PathBuf::from("C:\\proj\\src\\a\\x.rs"),
            PathBuf::from("D:\\out\\src_a_x.rs"),
        )]
    );
}
