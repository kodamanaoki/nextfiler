//! Safety tests for destructive operations on reparse points (junctions / symbolic links)
//! (#1402).
//!
//! An implementation that follows the link **destroys the real data of the link target** (a
//! deletion removes its contents, and a timestamp change rewrites the target's timestamps).
//! Here deletion, timestamp change and copy/move are run against real links, and each time we
//! check that "the real item at the link target is untouched".
//!
//! How the links are made (a junction can always be made / a symbolic link needs a privilege, so
//! it is skipped) is gathered in [`crate::tests::links`]. The traversal guard of the cross-FS
//! copy (#1516) uses the same links as its material, so they were placed where both can use
//! them.

use super::*;
use crate::domain::file_system::FileType;
use crate::infrastructure::com_scope::ComScope;
use crate::tests::links::{
    is_reparse_point, link_is_gone, make_junction, set_reparse_tag, try_dir_symlink,
    try_file_symlink,
};
use crate::tests::recycle_bin::{Recycled, SweptTempDir, temp_dir};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// The set of real items at the link targets. Whether `target_dir/payload.txt` and
/// `target_file` are untouched decides "did it follow the link and destroy them".
struct Fixture {
    _temp: SweptTempDir,
    root: PathBuf,
    target_dir: PathBuf,
    target_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        // The material is sent to the Recycle Bin, so use a temporary directory whose name
        // carries a mark and the PID (#1786).
        let temp = temp_dir();
        let root = temp.path().to_path_buf();
        let target_dir = root.join("target");
        std::fs::create_dir(&target_dir).expect("target dir");
        std::fs::write(target_dir.join("payload.txt"), b"important data").expect("payload");
        let target_file = root.join("targetfile.txt");
        std::fs::write(&target_file, b"important file").expect("target file");
        Fixture {
            _temp: temp,
            root,
            target_dir,
            target_file,
        }
    }

    /// The link-target directory and its contents are left as they were.
    fn assert_target_dir_intact(&self, what: &str) {
        assert!(
            self.target_dir.is_dir(),
            "{what}: the link-target directory itself is gone: {}",
            self.target_dir.display()
        );
        let payload = self.target_dir.join("payload.txt");
        assert!(
            payload.exists(),
            "{what}: followed the link and deleted the contents of the target: {}",
            payload.display()
        );
        assert_eq!(
            std::fs::read(&payload).expect("read payload"),
            b"important data",
            "{what}: the contents of the link target were rewritten"
        );
    }

    /// The link-target file is left as it was.
    fn assert_target_file_intact(&self, what: &str) {
        assert_eq!(
            std::fs::read(&self.target_file).unwrap_or_default(),
            b"important file",
            "{what}: followed the link and destroyed the target file: {}",
            self.target_file.display()
        );
    }
}

/// The modification time of the link itself (not followed).
fn own_modified(path: &Path) -> SystemTime {
    std::fs::symlink_metadata(path)
        .expect("symlink_metadata")
        .modified()
        .expect("modified")
}

fn assert_close(actual: SystemTime, expected: SystemTime, what: &str) {
    let diff = actual
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    assert!(
        diff < Duration::from_secs(2),
        "{what}: too far from the expected timestamp (difference {diff:?})"
    );
}

// ---------------------------------------------------------------- listing

/// `list_directory` carries the junction's reparse tag (0xA0000003), and 0 for an ordinary file
/// (#1481).
#[test]
fn list_directory_carries_reparse_tag_for_junction() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.list_directory(&fx.root, &mut sink, None).expect("list");

    let find = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the listing"))
    };
    let j = find("J");
    assert_eq!(j.reparse_tag, 0xA000_0003);
    assert!(j.is_link_reparse_point());
    let f = find("targetfile.txt");
    assert_eq!(f.reparse_tag, 0);
    assert!(!f.is_link_reparse_point());
}

/// A file with a deduplication (0x8000_0013) tag is returned as type `File`, and one with a
/// link-type tag (AF_UNIX 0x8000_0023) as type `Symlink`. This holds in **both** the listing
/// (`list_directory`) and the single-item fetch (`get_item`) (#2402).
///
/// Fails when: the classification in `query.rs` goes back to judging by the reparse attribute
/// alone, or only one of the listing / single-item classifications is written. Reading a file
/// with a synthetic tag gives 1920, so the contents are not read.
#[test]
fn list_directory_types_a_dedup_tagged_file_as_file() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let dedup = fx.root.join("dedup.bin");
    let unix = fx.root.join("afunix.bin");
    std::fs::write(&dedup, b"x").expect("dedup file");
    std::fs::write(&unix, b"x").expect("afunix file");
    set_reparse_tag(&dedup, 0x8000_0013);
    set_reparse_tag(&unix, 0x8000_0023);

    let fs = LocalFileSystem::new();
    let mut sink = crate::domain::file_system::VecSink::default();
    fs.list_directory(&fx.root, &mut sink, None).expect("list");
    let find = |name: &str| {
        sink.items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("{name} is not in the listing"))
            .clone()
    };

    let check = |d: &FileItem, u: &FileItem, via: &str| {
        assert_eq!(d.file_type, FileType::File, "{via}: dedup is File");
        assert_eq!(d.reparse_tag, 0x8000_0013, "{via}");
        assert!(d.is_reparse_point(), "{via}");
        assert!(!d.is_opaque_reparse_point(), "{via}");
        assert_eq!(u.file_type, FileType::Symlink, "{via}: AF_UNIX is Symlink");
        assert!(u.is_opaque_reparse_point(), "{via}");
    };
    check(&find("dedup.bin"), &find("afunix.bin"), "list_directory");
    let d = fs.get_item(&dedup).expect("get_item dedup");
    let u = fs.get_item(&unix).expect("get_item afunix");
    check(&d, &u, "get_item");
}

// ---------------------------------------------------------------- deletion

/// Recycle Bin deletion (D) removes only the junction itself and does not drag in the contents
/// of the link target.
#[test]
fn trash_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&link));
    result.expect("Recycle Bin deletion of a junction");

    assert!(link_is_gone(&link), "the junction itself was not removed");
    fx.assert_target_dir_intact("Recycle Bin deletion of a junction");
}

/// Permanent deletion (Shift+D) likewise removes only the junction itself.
#[test]
fn permanent_delete_of_a_junction_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(std::slice::from_ref(&link), None, None, None, None)
        .expect("permanent deletion of a junction");

    assert!(link_is_gone(&link), "the junction itself was not removed");
    fx.assert_target_dir_intact("permanent deletion of a junction");
}

/// `remove_empty_dir` (#2029) refuses the junction itself and does not drag in the contents of
/// the link target.
///
/// The target (`target_dir`) is not empty (it holds `payload.txt`) — a reparse point can be
/// removed even when its link target is not empty, so this checks the contract of looking at
/// `FILE_ATTRIBUTE_REPARSE_POINT` first and refusing.
#[test]
fn remove_empty_dir_refuses_a_junction_and_keeps_the_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let result = fs.remove_empty_dir(&link);

    assert!(result.is_err(), "a junction must not be removable");
    assert!(!link_is_gone(&link), "the junction itself was removed");
    fx.assert_target_dir_intact("remove_empty_dir refusing a junction");
}

/// Even when a **folder that contains a junction** is deleted, the real item at the link target
/// is not dragged in.
///
/// This is the main accident scenario. Unlike removing a top-level link, here the link is met
/// in the middle of a recursive deletion. Check it with both Recycle Bin deletion and permanent
/// deletion.
#[test]
fn deleting_a_folder_that_contains_a_junction_keeps_the_link_target() {
    for permanent in [false, true] {
        let _com = ComScope::new();
        let fx = Fixture::new();
        let outer = fx.root.join("outer");
        std::fs::create_dir(&outer).expect("outer");
        std::fs::write(outer.join("own.txt"), b"own").expect("own file");
        make_junction(&outer.join("J"), &fx.target_dir);

        let fs = LocalFileSystem::new();
        // Only the side that sends to the Recycle Bin needs the guard (permanent deletion does
        // not go through the Recycle Bin, so it leaves no remnants).
        let mut _trash = None;
        let what = if permanent {
            fs.delete_items_permanently(std::slice::from_ref(&outer), None, None, None, None)
                .expect("permanent deletion of a folder containing a junction");
            "permanent deletion of a folder containing a junction"
        } else {
            let (guard, result) = Recycled::send(&fs, std::slice::from_ref(&outer));
            result.expect("Recycle Bin deletion of a folder containing a junction");
            _trash = Some(guard);
            "Recycle Bin deletion of a folder containing a junction"
        };

        assert!(
            link_is_gone(&outer),
            "{what}: the folder itself was not removed"
        );
        fx.assert_target_dir_intact(what);
    }
}

/// Even for a directory symbolic link, both Recycle Bin deletion and permanent deletion remove
/// only the link itself.
#[test]
fn delete_of_a_directory_symlink_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("DS_trash");
    if !try_dir_symlink(&trashed, &fx.target_dir) {
        return;
    }
    let permanent = fx.root.join("DS_perm");
    assert!(try_dir_symlink(&permanent, &fx.target_dir));

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&trashed));
    result.expect("Recycle Bin deletion of a directory symbolic link");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("permanent deletion of a directory symbolic link");

    assert!(
        link_is_gone(&trashed),
        "the link itself was not removed (Recycle Bin)"
    );
    assert!(
        link_is_gone(&permanent),
        "the link itself was not removed (permanent)"
    );
    fx.assert_target_dir_intact("deletion of a directory symbolic link");
}

/// Even when a file symbolic link is deleted, the link-target file remains.
#[test]
fn delete_of_a_file_symlink_keeps_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();

    let trashed = fx.root.join("FS_trash.txt");
    if !try_file_symlink(&trashed, &fx.target_file) {
        return;
    }
    let permanent = fx.root.join("FS_perm.txt");
    assert!(try_file_symlink(&permanent, &fx.target_file));

    let fs = LocalFileSystem::new();
    let (_trash, result) = Recycled::send(&fs, std::slice::from_ref(&trashed));
    result.expect("Recycle Bin deletion of a file symbolic link");
    fs.delete_items_permanently(std::slice::from_ref(&permanent), None, None, None, None)
        .expect("permanent deletion of a file symbolic link");

    assert!(
        link_is_gone(&trashed),
        "the link itself was not removed (Recycle Bin)"
    );
    assert!(
        link_is_gone(&permanent),
        "the link itself was not removed (permanent)"
    );
    fx.assert_target_file_intact("deletion of a file symbolic link");
}

/// Permanent deletion without elevation (#2368; deleting the set-aside item of a link
/// replacement and removing the link on rollback) is also the same as ordinary permanent
/// deletion in the first pass, so it removes only the link itself and can remove an ordinary
/// file.
#[test]
fn permanent_delete_without_elevation_removes_only_the_link() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let plain = fx.root.join("plain.txt");
    std::fs::write(&plain, b"x").unwrap();
    let junction = fx.root.join("J_noelev");
    make_junction(&junction, &fx.target_dir);

    let fs = LocalFileSystem::new();
    fs.delete_permanently_without_elevation(&[plain.clone(), junction.clone()])
        .expect("permanent deletion without elevation");

    assert!(
        std::fs::symlink_metadata(&plain).is_err(),
        "the ordinary file was not removed"
    );
    assert!(
        link_is_gone(&junction),
        "the junction itself was not removed"
    );
    fx.assert_target_dir_intact("permanent deletion without elevation");

    let file_link = fx.root.join("FS_noelev.txt");
    if !try_file_symlink(&file_link, &fx.target_file) {
        return;
    }
    fs.delete_permanently_without_elevation(std::slice::from_ref(&file_link))
        .expect("permanent deletion of a file symbolic link without elevation");
    assert!(link_is_gone(&file_link), "the link itself was not removed");
    fx.assert_target_file_intact("permanent deletion of a file symbolic link without elevation");
}

// ------------------------------------------------- timestamp change

/// A timestamp change (T) changes the timestamps of the junction itself and not those of the
/// link target (#1402).
///
/// Removing `FILE_FLAG_OPEN_REPARSE_POINT` from `CreateFileW` makes the "link target did not
/// move" side of these asserts fail (measured: the target's modification time was rewritten to
/// the new timestamp).
#[test]
fn update_timestamps_on_a_junction_does_not_touch_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    // Put a known base timestamp on the link target (well apart from the link's own new
    // timestamp).
    let base = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_dir, None, Some(base), None, None)
        .expect("set the base timestamp of the link target");

    let new_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(new_time), None, None)
        .expect("timestamp change of a junction");

    // Check first that the link target did not move, so that the content of the accident can be
    // named directly.
    assert_close(
        own_modified(&fx.target_dir),
        base,
        "the modification time of the link target was rewritten (the link was followed)",
    );
    assert_close(
        own_modified(&link),
        new_time,
        "the modification time of the junction itself",
    );
    fx.assert_target_dir_intact("timestamp change of a junction");
}

/// Even for a file symbolic link, the target of the change is the link itself and the link
/// target does not move.
#[test]
fn update_timestamps_on_a_file_symlink_does_not_touch_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("FS.txt");
    if !try_file_symlink(&link, &fx.target_file) {
        return;
    }

    let fs = LocalFileSystem::new();
    let base = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_file, None, Some(base), None, None)
        .expect("set the base timestamp of the link target");

    let new_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(new_time), None, None)
        .expect("timestamp change of a symbolic link");

    assert_close(
        own_modified(&fx.target_file),
        base,
        "the modification time of the link target was rewritten (the link was followed)",
    );
    assert_close(own_modified(&link), new_time, "link's own modified time");
    fx.assert_target_file_intact("timestamp change of a symbolic link");
}

/// The read side also looks at the link itself. This is needed so that the dialog's initial
/// value and the old value for Undo do not disagree with the write target (the link itself)
/// (#1402).
#[test]
fn read_timestamps_returns_the_links_own_timestamps() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let link = fx.root.join("J");
    make_junction(&link, &fx.target_dir);

    let fs = LocalFileSystem::new();
    let target_time = SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    fs.update_timestamps(&fx.target_dir, None, Some(target_time), None, None)
        .expect("set the timestamp of the link target");
    let link_time = SystemTime::now() - Duration::from_secs(3600);
    fs.update_timestamps(&link, None, Some(link_time), None, None)
        .expect("set the timestamp of the link");

    let read = fs.read_timestamps(&link).expect("read_timestamps");
    assert_close(
        read.modified.expect("modified"),
        link_time,
        "read_timestamps returns the timestamp of the link target",
    );
}

// -------------------------------------------------------- copy / move

/// Pins as the specification that the contents of the link target are not lost by copying or
/// moving a junction, and the current behavior (copy = duplicate the real item / move = stays a
/// link) (#1402).
///
/// A move "stays a link" only **within the same volume** (it completes under the `TempDir`).
/// A move across volumes has not been measured, so nothing is claimed about it here.
#[test]
fn copy_and_move_of_a_junction_keep_the_link_target() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let dest = fx.root.join("dest");
    std::fs::create_dir(&dest).expect("dest");

    let copied_src = fx.root.join("J_copy");
    make_junction(&copied_src, &fx.target_dir);
    transfer::copy_items(
        std::slice::from_ref(&copied_src),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy of a junction");
    let copied = dest.join("J_copy");

    let moved_src = fx.root.join("J_move");
    make_junction(&moved_src, &fx.target_dir);
    transfer::move_items(
        std::slice::from_ref(&moved_src),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move of a junction");
    let moved = dest.join("J_move");

    // A copy follows the link and duplicates the real item of the link target (the copy
    // destination is not a junction).
    assert!(
        !is_reparse_point(&copied),
        "the copy is a junction (measured: the link is not duplicated, the real item is)"
    );
    assert!(
        copied.join("payload.txt").exists(),
        "the contents of the link target were not duplicated into the copy"
    );

    // A move within the same volume carries the junction as it is, and it disappears from the
    // source.
    assert!(
        is_reparse_point(&moved),
        "the move destination is no longer a junction (a same-volume move carries the link as is)"
    );
    assert!(
        link_is_gone(&moved_src),
        "the junction at the move source remains"
    );
    assert!(
        moved.join("payload.txt").exists(),
        "the moved junction does not point at the link target"
    );

    fx.assert_target_dir_intact("copy/move of a junction");
}

/// As a location, a file symbolic link is a file and a folder link stays a folder (PR#3169
/// review): a `--new-window` argument naming a file link opens its parent with the link selected,
/// as the plain launch does, while `get_item` keeps the link type the scans rely on.
///
/// Fails when: `location_item` returns `Symlink` for a file link again (the link is listed as a
/// folder and the listing fails), or turns a junction / directory link into a file.
#[test]
fn location_item_reads_a_file_link_as_a_file_and_a_folder_link_as_a_folder() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let fs = LocalFileSystem::new();

    let junction = fx.root.join("J_location");
    make_junction(&junction, &fx.target_dir);
    assert_eq!(
        fs.location_item(&junction).unwrap().file_type,
        FileType::Directory,
        "a junction is a folder"
    );

    let dir_link = fx.root.join("DS_location");
    if try_dir_symlink(&dir_link, &fx.target_dir) {
        assert_eq!(
            fs.location_item(&dir_link).unwrap().file_type,
            FileType::Directory,
            "a directory symbolic link is a folder"
        );
    }

    let file_link = fx.root.join("FS_location.txt");
    if !try_file_symlink(&file_link, &fx.target_file) {
        return;
    }
    assert_eq!(
        fs.get_item(&file_link).unwrap().file_type,
        FileType::Symlink,
        "precondition: get_item keeps the link type"
    );
    assert_eq!(
        fs.location_item(&file_link).unwrap().file_type,
        FileType::File,
        "a file symbolic link is a file as a location"
    );
}
