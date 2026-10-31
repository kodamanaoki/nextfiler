//! A cross-FS streaming copy does not follow a reparse point (#1516).
//!
//! Local-to-local copy/move is left to `IFileOperation`, so this hole exists only in the own copy
//! route (`cross_fs_copy_items`) from local to cloud / SFTP / FTP / WebDAV. Making the destination
//! a `MockFileSystem` removes the need for a real cloud and lets **only the source side be the
//! real local FS**.
//!
//! Making the source real is the point. The local FS returns a directory junction not as
//! `FileType::Symlink` but as `FileType::Directory` + `FILE_ATTRIBUTE_REPARSE_POINT`, so
//! `is_dir()` is true and it descends into it. Merely setting the attribute bit on a mock does
//! not confirm "whether it really is enumerated that way".

use super::super::{ItemOutcome, ItemOutcomeKind, cross_fs_copy_items};
use crate::domain::error::AppError;
use crate::domain::file_system::FileSystem;
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::links::{make_junction, try_file_symlink};
use crate::tests::mocks::{CallLog, FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

/// A wrapper that makes the destination a separate instance from the source to force the
/// cross-FS route. `is_same_filesystem` is instance identity, so a separate instance is always
/// treated as a different FS.
struct DestFs(Arc<MockFileSystem>);

impl FileSystem for DestFs {
    fn list_directory(
        &self,
        p: &Path,
        sink: &mut dyn crate::domain::file_system::ListingSink,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), AppError> {
        self.0.list_directory(p, sink, cancel)
    }
    fn exists(&self, p: &Path) -> bool {
        self.0.exists(p)
    }
    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        self.0.list_drives()
    }
    fn get_item(&self, p: &Path) -> Result<crate::domain::file_system::FileItem, AppError> {
        self.0.get_item(p)
    }
    fn as_writable(&self) -> Option<&dyn crate::domain::file_system::WritableFileSystem> {
        Some(self.0.as_ref())
    }
    fn open_read(&self, p: &Path) -> Result<Box<dyn std::io::Read + Send>, AppError> {
        self.0.open_read(p)
    }
}

/// The destination root. It is given a drive so that `join_child` treats it as an absolute path.
const DEST_ROOT: &str = "C:\\dest";

/// Runs `cross_fs_copy_items` with the real local FS as the source and a `MockFileSystem` as the
/// destination.
///
/// **It is wrapped in a separate thread + `recv_timeout`.** Without the traversal guard it would
/// descend a junction cycle endlessly and stop only when it hits `MAX_PATH` — a state relying on
/// an accidental safeguard. If it regressed to a condition where that safeguard does not work
/// (a short origin, or a future move toward the `\\?\` form), calling it naively would hang the
/// whole test run, so it would be "never finishes" rather than "failed", and the cause could not
/// be read in CI.
fn copy_from_local(
    srcs: Vec<PathBuf>,
    dest: &Arc<MockFileSystem>,
    secs: u64,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest.clone()));

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
        let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
        let out = cross_fs_copy_items(
            srcs,
            None,
            None,
            src_fs,
            PathBuf::from(DEST_ROOT),
            dest_fs,
            &|_| {},
            None,
            &mut conflict,
            false,
            None,
            None,
        );
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(secs))
        .expect("the copy never returns: it follows a reparse point into a junction cycle (#1516)");
    handle.join().unwrap();
    out
}

/// The list of paths of directories created at the destination (the record of `create_dir`
/// calls).
fn created_dirs(dest: &MockFileSystem) -> Vec<PathBuf> {
    dest.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::CreateDir(p, n) => Some(crate::domain::fs_boundary_path::join_child(&p, &n)),
            _ => None,
        })
        .collect()
}

/// The number of files written to the destination whose name is `name`.
fn written_named(dest: &MockFileSystem, name: &str) -> usize {
    dest.get_calls()
        .into_iter()
        .filter(|c| match c {
            CallLog::OpenWrite(p, _) => p.file_name().is_some_and(|n| n == name),
            _ => false,
        })
        .count()
}

/// A cross-FS copy of a folder that contains a junction below it.
///
/// This pins both that it does not descend into the link and that it does not carry the link
/// target's entity twice. `tree/loop` points at `tree` itself (a junction pointing at its own
/// ancestor, like `C:\Users\<user>\Application Data`), so following it goes endlessly deep as
/// `tree/loop/loop/loop/…`.
///
/// In the measurement with the guard removed (#1516), it descended 42 levels, created 43 empty
/// folders at the destination, and then the whole job failed with `ERROR_PATH_NOT_FOUND`. The
/// queue is LIFO and descends from the link's side, so **not a single byte of `leaf.txt` is
/// written**. Therefore "it returns with an error" must not be made the expected value — that it
/// did not descend is checked by the folders created at the destination.
#[test]
fn a_junction_inside_the_tree_is_not_followed() {
    let temp = TempDir::new().expect("temp dir");
    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    make_junction(&tree.join("loop"), &tree);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    // The outcome kind is handled by `skipping_a_link_keeps_the_move_source`. Here only the
    // traversal is checked.
    let (_outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "the copy failed: {result:?}");

    // It does not descend into the junction = `loop` is not created at the destination.
    let dirs = created_dirs(&dest);
    assert!(
        !dirs.iter().any(|p| p.ends_with("loop")),
        "it followed the junction and replicated it at the destination: {dirs:?}"
    );
    assert_eq!(
        dirs,
        vec![PathBuf::from(DEST_ROOT).join("tree")],
        "only the top-level folder should be created"
    );

    // The link target's entity (= tree itself) is not carried twice.
    assert_eq!(
        written_named(&dest, "leaf.txt"),
        1,
        "the link target's entity is transferred twice"
    );
    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("tree").join("leaf.txt")),
        Some(b"leaf".to_vec()),
        "contents other than the link are carried normally"
    );
}

/// An item whose link was skipped is not a "complete copy" (#1516).
///
/// If this is `Copied`, a cross-FS Move deletes the source. Even if the link target's entity is
/// intact, **the junction itself silently disappears**, so it is made `CopiedPartial`, the same
/// as a conflict skip, and the source is kept. `MoveJob` decides what to delete by looking only
/// at this kind.
#[test]
fn skipping_a_link_keeps_the_move_source() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("target");
    std::fs::create_dir(&target).expect("target");
    std::fs::write(target.join("payload.txt"), b"important data").expect("payload");

    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    make_junction(&tree.join("link"), &target);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "the copy failed: {result:?}");

    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "treated as a complete copy although the link was skipped (Move would delete the source): {outcomes:?}"
    );
    assert_eq!(
        written_named(&dest, "payload.txt"),
        0,
        "it is carrying the link target's contents"
    );

    // The link target's entity stays as it was (the traversal did not touch it).
    assert_eq!(
        std::fs::read(target.join("payload.txt")).expect("read payload"),
        b"important data"
    );
}

/// A file symbolic link is skipped as well.
///
/// A file's reparse point is enumerated as `FileType::Symlink`, so `is_dir()` is false, i.e. it
/// does not form a cycle. It is still skipped because following it carries the link target's
/// entity twice, and because the other 5 places that recurse (folder size / sync / duplicate
/// search / search / view properties) all reject it by `is_reparse_point()` rather than by kind.
///
/// Creating a symbolic link requires a privilege, so the test is skipped in environments where
/// it cannot be created.
#[test]
fn a_file_symlink_inside_the_tree_is_not_followed() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("targetfile.txt");
    std::fs::write(&target, b"important file").expect("target file");

    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).expect("tree");
    std::fs::write(tree.join("leaf.txt"), b"leaf").expect("leaf");
    if !try_file_symlink(&tree.join("link.txt"), &target) {
        return;
    }

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![tree.clone()], &dest, 60);
    assert!(result.is_ok(), "the copy failed: {result:?}");

    assert_eq!(
        written_named(&dest, "link.txt"),
        0,
        "it followed the file symbolic link and carried the link target's entity"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "treated as a complete copy although the link was skipped: {outcomes:?}"
    );
}

/// An origin the user explicitly selected is descended into once even if it is itself a junction
/// (#1516).
///
/// The same rule as folder size (`application::folder_size`). Creating an empty folder in answer
/// to "I want to upload this junction to the cloud" is not an answer, and it also matches
/// local-to-local copy replicating the link target's entity (measured and specified in #1402).
///
/// A reparse point below the descended origin is rejected, so it ends in finite time even if the
/// origin points at its own ancestor. To confirm that, one more junction is placed inside the
/// link target.
#[test]
fn the_selected_root_is_descended_once_even_if_it_is_a_junction() {
    let temp = TempDir::new().expect("temp dir");
    let target = temp.path().join("target");
    std::fs::create_dir(&target).expect("target");
    std::fs::write(target.join("payload.txt"), b"important data").expect("payload");
    // A nested junction inside the link target (pointing at its own parent). It is one level
    // below the origin, so it is rejected.
    make_junction(&target.join("inner"), &target);

    let link = temp.path().join("link");
    make_junction(&link, &target);

    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, _unfinished, result) = copy_from_local(vec![link.clone()], &dest, 60);
    assert!(result.is_ok(), "the copy failed: {result:?}");

    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("link").join("payload.txt")),
        Some(b"important data".to_vec()),
        "the contents of the origin junction were not carried (the origin is descended into once)"
    );
    let dirs = created_dirs(&dest);
    assert!(
        !dirs.iter().any(|p| p.ends_with("inner")),
        "it followed even the junction one level below the origin: {dirs:?}"
    );
    // The origin itself was "descended into", so it would be a complete copy. Because there is an
    // `inner` rejected inside, it becomes partial.
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "{outcomes:?}"
    );
}

/// Runs `cross_fs_copy_items` with a mock FS as the source (synchronously; a synthetic tag
/// cannot be read on a real FS).
fn copy_from_mock(
    src: &Arc<MockFileSystem>,
    srcs: Vec<PathBuf>,
    dest: &Arc<MockFileSystem>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let src_fs: Arc<dyn FileSystem> = Arc::new(DestFs(src.clone()));
    let dest_fs: Arc<dyn FileSystem> = Arc::new(DestFs(dest.clone()));
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from(DEST_ROOT),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    )
}

/// A deduplicated file below (a reparse point whose contents can be read transparently) is
/// carried as an entity. A tag that cannot be read (AF_UNIX) is, as before, not carried, and is
/// listed in the unfinished list and made `CopiedPartial` (#2402).
///
/// Reading a file with a synthetic tag on a real FS fails with 1920, so the source is a mock.
///
/// Fails when: the child decision in `copy_one_item` is reverted to `is_reparse_point()` (the
/// deduplicated child is not written, and it becomes `CopiedPartial` instead of `Copied`).
#[test]
fn a_dedup_file_inside_the_tree_is_copied() {
    use crate::domain::file_system::{FileItem, FileType};
    let src = Arc::new(MockFileSystem::new(vec![]));
    let tree = PathBuf::from(r"C:\src\tree");
    src.mark_as_dir(tree.clone());
    let dedup_path = tree.join("dedup.bin");
    let sock_path = tree.join("sock");
    src.set_read_data(dedup_path.clone(), b"dedup-body".to_vec());
    src.set_directory_listing(
        tree.clone(),
        vec![
            FileItem::new(
                "dedup.bin".to_string(),
                dedup_path,
                FileType::File,
                10,
                None,
                0x400 | 0x20,
            )
            .with_reparse_tag(0x8000_0013),
        ],
    );
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, unfinished, result) = copy_from_mock(&src, vec![tree.clone()], &dest);
    assert!(result.is_ok(), "the copy failed: {result:?}");
    assert_eq!(
        dest.get_write_data(&PathBuf::from(DEST_ROOT).join("tree").join("dedup.bin")),
        Some(b"dedup-body".to_vec()),
        "the deduplicated file was not carried to the destination"
    );
    assert!(
        unfinished.is_empty(),
        "must not be listed as unfinished: {unfinished:?}"
    );
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::Copied { .. },
                ..
            }]
        ),
        "everything was carried, so it is a complete copy (Move may delete the source): {outcomes:?}"
    );

    // Comparison: a tag that cannot be read is, as before, not carried, and is listed as
    // unfinished and made a partial copy.
    src.set_directory_listing(
        tree.clone(),
        vec![
            FileItem::new(
                "sock".to_string(),
                sock_path.clone(),
                FileType::File,
                0,
                None,
                0x400 | 0x20,
            )
            .with_reparse_tag(0x8000_0023),
        ],
    );
    let dest = Arc::new(MockFileSystem::new(vec![]));
    let (outcomes, unfinished, result) = copy_from_mock(&src, vec![tree], &dest);
    assert!(result.is_ok(), "the copy failed: {result:?}");
    assert_eq!(written_named(&dest, "sock"), 0);
    assert_eq!(unfinished.len(), 1, "{unfinished:?}");
    assert_eq!(unfinished[0].src, sock_path);
    assert!(
        matches!(
            outcomes.as_slice(),
            [ItemOutcome {
                kind: ItemOutcomeKind::CopiedPartial { .. },
                ..
            }]
        ),
        "{outcomes:?}"
    );
}
