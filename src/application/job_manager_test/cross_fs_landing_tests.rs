//! A cross-FS streaming copy returns an item that landed on a pre-existing item at the destination
//! as `Landed` (#2532).
//!
//! If a merged folder or a file replaced with [Overwrite] were recorded as an "undoable item" by a move and its
//! Undo / Redo, the next undo would carry away the user's pre-existing contents along with it. A
//! folder merge cannot be told apart from the return value of the target FS's `create_dir`
//! (`MockFileSystem::create_dir` returns `Ok` even for an existing one — the same shape as the S3
//! marker PUT being idempotent), so `copy_one_item` checks with `try_exists` before creating. Here
//! `cross_fs_copy_items` is called directly to pin that decision down.

use super::super::{ItemOutcome, ItemOutcomeKind, cross_fs_copy_items};
use super::id_based_cross_fs_tests::GdMockFs;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, ListingSink, WritableFileSystem};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::file_system_mock::CallLog;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A wrapper that makes the destination a separate instance from the source (`is_same_filesystem`
/// is instance identity).
///
/// **It forwards `try_exists` to the inner FS.** The default `try_exists` of the `FileSystem` trait
/// only calls `exists`, so without forwarding, the `Err` returned by `presence_unknown` would not
/// arrive and the test that tries "existence unknown" would run on a false premise (a plain
/// "absent").
struct DestFs(Arc<MockFileSystem>);

impl FileSystem for DestFs {
    fn list_directory(
        &self,
        p: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &Path) -> bool {
        self.0.exists(p)
    }
    fn try_exists(&self, p: &Path) -> Result<bool, AppError> {
        self.0.try_exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &Path) -> Result<FileItem, AppError> {
        self.0.get_item(p)
    }
    fn as_writable(&self) -> Option<&dyn WritableFileSystem> {
        Some(self.0.as_ref())
    }
    fn open_read(&self, p: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
}

/// Destination root of a path-based FS.
const DEST_ROOT: &str = "C:\\dest";

/// Runs `cross_fs_copy_items` with `src` as the source and `dest_fs` as the destination root
/// `dest_root`, and returns the per-item results. The copy itself must have succeeded (an `Err`
/// fails right here).
fn copy_outcomes(
    srcs: Vec<PathBuf>,
    src: MockFileSystem,
    dest_root: &str,
    dest_fs: Arc<dyn FileSystem>,
    choice: OverwriteChoice,
) -> Vec<ItemOutcome> {
    let src_fs: Arc<dyn FileSystem> = Arc::new(src);
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from(dest_root),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "the copy failed: {result:?}");
    outcomes
}

/// A source FS holding an empty folder `path`. `get_item` returns `Directory` and enumeration
/// yields 0 items.
fn source_with_empty_folder(path: &str) -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    src.mark_as_dir(PathBuf::from(path));
    src.set_directory_listing(PathBuf::from(path), vec![]);
    src
}

/// A source FS holding a file `path` with contents `body`.
fn source_with_file(path: &str, body: &[u8]) -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    src.set_read_data(PathBuf::from(path), body.to_vec());
    src
}

/// When a folder of the same name already exists at the destination, the top-level folder is
/// returned as `Landed` (merge).
///
/// The mock's `create_dir` returns `Ok` even for an existing one — a merge cannot be told apart from
/// the return value, so the `try_exists` before creating is the only clue. Fails when: that check is
/// removed (the merge is folded into `Copied`, and the move's record carries the user's pre-existing
/// folder as an "undoable item").
#[test]
fn streaming_copy_into_existing_folder_reports_landed() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\a"]));
    dest.mark_as_dir(PathBuf::from("C:\\dest\\a"));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Landed {
            dest: PathBuf::from("C:\\dest\\a")
        }
    );
}

/// When a folder absent from the destination is newly created, the result is `Copied`.
///
/// Fails when: the decision is over-tightened so that even a new creation counts as a landing, or
/// the just-created folder itself is seen as "existing" (the undoable record would always be empty
/// and Undo would stop working).
#[test]
fn streaming_copy_into_fresh_folder_reports_copied() {
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Copied {
            dest: PathBuf::from("C:\\dest\\a")
        }
    );
}

/// When it is **unknown** what has the name of the folder at the destination (`try_exists` is `Err`),
/// the transfer stops and nothing is created (the owner's decision in #3423; before, it was treated as
/// a merge). Fails when: `Err` is taken for "absent" or for "a folder is there".
#[test]
fn unknown_presence_of_the_destination_folder_stops_the_transfer() {
    let dest = Arc::new(MockFileSystem::new(vec![]).presence_unknown(vec!["C:\\dest\\a"]));
    // Check the premise: the `Err` arrives even through the wrapper (if forwarding is forgotten, the
    // test goes green on a plain "absent").
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest.clone()));
    assert!(
        dest_fs.try_exists(Path::new("C:\\dest\\a")).is_err(),
        "the wrapper does not forward try_exists"
    );
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);

    let (outcomes, unfinished, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\a")],
        None,
        None,
        Arc::new(source_with_empty_folder("C:\\src\\a")),
        PathBuf::from(DEST_ROOT),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_err());
    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Failed { wrote: false });
    assert_eq!(unfinished.len(), 1, "{unfinished:?}");
    assert!(
        !dest
            .get_calls()
            .iter()
            .any(|c| matches!(c, CallLog::CreateDir(..)))
    );
}

/// The same for a file (#3423): nothing is written when it is unknown whether an item is there. Fails
/// when: the failed lookup is taken for "absent" (the write would replace an existing file unasked).
#[test]
fn unknown_presence_of_the_destination_file_stops_the_transfer() {
    let dest = Arc::new(MockFileSystem::new(vec![]).presence_unknown(vec!["C:\\dest\\a.txt"]));
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, false);

    let (outcomes, _, result) = cross_fs_copy_items(
        vec![PathBuf::from("C:\\src\\a.txt")],
        None,
        None,
        Arc::new(source_with_file("C:\\src\\a.txt", b"new")),
        PathBuf::from(DEST_ROOT),
        Arc::new(DestFs(dest.clone())),
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );

    assert!(result.is_err());
    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Failed { wrote: false });
    assert_eq!(dest.get_write_data(Path::new("C:\\dest\\a.txt")), None);
}

/// A link of the folder's name is entered as before (#3423): FTP lists a link to a folder without
/// following it. Fails when: whatever is not `Directory` is taken for an item of the other kind.
#[test]
fn a_link_of_the_folders_name_is_merged_into() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\a"]));
    dest.mark_as_symlink(PathBuf::from("C:\\dest\\a"));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        DEST_ROOT,
        Arc::new(DestFs(dest)),
        OverwriteChoice::Overwrite,
    );

    assert!(
        matches!(outcomes[0].kind, ItemOutcomeKind::Landed { .. }),
        "{:?}",
        outcomes[0].kind
    );
}

/// Only the top-level folder is looked up when the tree is created anew: nothing can be in the folders
/// the transfer has just made. Fails when: every folder underneath costs a round trip (#3423).
#[test]
fn a_fresh_tree_is_looked_up_only_at_the_top() {
    let src = source_with_empty_folder("C:\\src\\a\\b\\c");
    for (dir, child) in [("C:\\src\\a", "b"), ("C:\\src\\a\\b", "c")] {
        src.mark_as_dir(PathBuf::from(dir));
        src.set_directory_listing(
            PathBuf::from(dir),
            vec![FileItem::new(
                child.to_string(),
                Path::new(dir).join(child),
                crate::domain::FileType::Directory,
                0,
                None,
                0,
            )],
        );
    }
    let dest = Arc::new(MockFileSystem::new(vec![]));

    copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        src,
        DEST_ROOT,
        Arc::new(DestFs(dest.clone())),
        OverwriteChoice::Overwrite,
    );

    let calls = dest.get_calls();
    let looked_up: Vec<PathBuf> = calls
        .iter()
        .filter_map(|c| match c {
            CallLog::Exists(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(looked_up, [PathBuf::from("C:\\dest\\a")], "{calls:?}");
    let created = calls
        .iter()
        .filter(|c| matches!(c, CallLog::CreateDir(..)))
        .count();
    assert_eq!(created, 3);
}

/// The synthetic path is not looked up on an ID-based destination (equivalent to Google Drive), and the
/// result is `Copied`.
///
/// A synthetic path (`{root}/a`) is not a valid id, and Google Drive creates a new item of the same
/// name, so no merge happens. Even if an existing one of the same name (`ID::old`) is present, the
/// result is not `Landed`. Fails when: the existence check is sent to an ID-based FS as well (an
/// `Exists` for the synthetic path appears in the inner call log).
#[test]
fn id_based_destination_is_not_probed_and_reports_copied() {
    const ROOT: &str = "ROOT";
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    dest_inner.mark_as_dir(PathBuf::from("ID::old"));
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("a", "ID::old"));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Copied {
            dest: PathBuf::from("ID::a")
        }
    );

    let synthetic = join_child(Path::new(ROOT), "a");
    let probed: Vec<PathBuf> = dest_inner
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            CallLog::Exists(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !probed.contains(&synthetic),
        "must not send an existence check to the synthetic path {synthetic:?} of an ID-based FS; got: {probed:?}"
    );
}

/// A folder is not carried next to an existing **file** of the name on an ID-based destination either
/// (the owner's decision in #3423). Fails when: the item found by name is not looked at there.
#[test]
fn id_based_destination_keeps_a_file_of_the_folders_name_alone() {
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    let dest_fs: Arc<dyn FileSystem> =
        Arc::new(GdMockFs::new(dest_inner.clone()).with_existing("a", "ID::old"));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        "ROOT",
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Failed { wrote: false });
}

/// The same when a folder of the name stands beside the file and the lookup answers with the folder
/// first (Google Drive). Fails when: only the first match is looked at.
#[test]
fn id_based_destination_finds_the_file_behind_a_folder_of_the_name() {
    let dest_inner = Arc::new(MockFileSystem::new(vec![]));
    dest_inner.mark_as_dir(PathBuf::from("ID::folder"));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(
        GdMockFs::new(dest_inner.clone())
            .with_existing("a", "ID::folder")
            .with_file_behind_folder("a", "ID::file"),
    );

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        source_with_empty_folder("C:\\src\\a"),
        "ROOT",
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Failed { wrote: false });
}

/// [Overwrite]ing an existing file at the top level gives `Landed`.
///
/// The job-wide "overwrote" flag alone does not tell which item landed on a pre-existing one. Fails
/// when: the overwrite arm does not set the per-item flag (`landed |= is_root`) (it is folded into
/// `Copied`).
#[test]
fn overwriting_a_top_level_file_reports_landed() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Overwrite,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].kind,
        ItemOutcomeKind::Landed {
            dest: PathBuf::from("C:\\dest\\f.txt")
        }
    );
}

/// [Keep both] leaves the existing one and writes under an alternative name, so the result is
/// `Copied` (not a landing).
///
/// Nothing is lost by undoing. Fails when: even KeepBoth is treated as a landing (it drops out of
/// the record, and the newly created alternative-name file can no longer be undone).
#[test]
fn keeping_both_for_a_top_level_file_reports_copied() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::KeepBoth,
    );

    assert_eq!(outcomes.len(), 1);
    let ItemOutcomeKind::Copied { dest } = &outcomes[0].kind else {
        panic!(
            "KeepBoth should be Copied (not Landed): {:?}",
            outcomes[0].kind
        );
    };
    assert_ne!(
        dest,
        &PathBuf::from("C:\\dest\\f.txt"),
        "should leave the existing one and write under an alternative name"
    );
}

/// A top-level file that was [Skip]ped is `Skipped`.
///
/// Fails when: a skip is returned as a landing or as copied (Move deletes the source and loses the
/// contents).
#[test]
fn skipping_a_top_level_file_reports_skipped() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\f.txt"]));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest));

    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\f.txt")],
        source_with_file("C:\\src\\f.txt", b"new body"),
        DEST_ROOT,
        dest_fs,
        OverwriteChoice::Skip,
    );

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].kind, ItemOutcomeKind::Skipped);
}

/// #3429: what went into an existing folder is listed with its landing, also between path-based file
/// systems, because the folder can hold the user's own files. Fails when: the items below are noted
/// only for an ID-based file system.
#[test]
fn streaming_copy_into_existing_folder_lists_what_arrived() {
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest\\a"]));
    dest.mark_as_dir(PathBuf::from("C:\\dest\\a"));
    let src = source_with_file("C:\\src\\a\\x.txt", b"x");
    src.mark_as_dir(PathBuf::from("C:\\src\\a"));
    src.set_directory_listing(
        PathBuf::from("C:\\src\\a"),
        vec![FileItem::new(
            "x.txt".to_string(),
            PathBuf::from("C:\\src\\a\\x.txt"),
            crate::domain::file_system::FileType::File,
            1,
            None,
            0,
        )],
    );
    let outcomes = copy_outcomes(
        vec![PathBuf::from("C:\\src\\a")],
        src,
        DEST_ROOT,
        Arc::new(DestFs(dest)),
        OverwriteChoice::Overwrite,
    );
    assert!(matches!(outcomes[0].kind, ItemOutcomeKind::Landed { .. }));
    assert_eq!(
        outcomes[0].descendants,
        vec![super::super::DescendantLanding {
            whole: false,
            src: PathBuf::from("C:\\src\\a\\x.txt"),
            dest: PathBuf::from("C:\\dest\\a\\x.txt"),
            rel_dir: vec!["a".to_string()],
        }]
    );
}
