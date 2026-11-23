//! A streaming cross-FS copy writes the Mark of the Web on the files it lands (#3213).
//!
//! The destination is a real `LocalFileSystem` over a temp directory (the mark is an NTFS stream),
//! and the source is a mock, or a real archive for the zone-inheritance case.

use super::super::cross_fs_copy_items;
use crate::domain::file_system::{FileItem, FileSystem, FileType};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::domain::zone_identifier::ZoneId;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::zone_identifier;
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

/// Copies `srcs` out of `src_fs` into `dest_root` on a real local FS. The copy must succeed.
fn copy_to_local(srcs: Vec<PathBuf>, src_fs: Arc<dyn FileSystem>, dest_root: &Path) {
    let dest_fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());
    let ui = FixedChoiceDelegate(OverwriteChoice::Overwrite);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        dest_root.to_path_buf(),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        None,
    );
    assert!(result.is_ok(), "the copy failed: {result:?}");
}

fn source_with_file(path: &str, body: &[u8]) -> MockFileSystem {
    let src = MockFileSystem::new(vec![]);
    src.set_read_data(PathBuf::from(path), body.to_vec());
    src
}

/// A source with no zone of its own is treated as a remote origin (Internet). Fails when: no mark is
/// written.
#[test]
fn copy_from_remote_marks_internet() {
    let dest = TempDir::new().unwrap();
    let src = source_with_file("C:\\src\\a.exe", b"MZ");

    copy_to_local(
        vec![PathBuf::from("C:\\src\\a.exe")],
        Arc::new(src),
        dest.path(),
    );

    assert_eq!(
        zone_identifier::read(&dest.path().join("a.exe")),
        Some(ZoneId::Internet)
    );
}

/// A source that answers `None` (no mark to carry) leaves the destination unmarked.
#[test]
fn copy_from_fs_without_zone_leaves_no_mark() {
    let dest = TempDir::new().unwrap();
    let src = source_with_file("C:\\src\\a.txt", b"x").with_fetched_copy_zone(None);

    copy_to_local(
        vec![PathBuf::from("C:\\src\\a.txt")],
        Arc::new(src),
        dest.path(),
    );

    assert!(dest.path().join("a.txt").exists());
    assert_eq!(zone_identifier::read(&dest.path().join("a.txt")), None);
}

/// The file under a folder is marked; the created folder is not. Fails when: files below the top
/// level are skipped, or folders get a mark.
#[test]
fn copy_marks_files_under_folders() {
    let dest = TempDir::new().unwrap();
    let src = MockFileSystem::new(vec![]);
    let dir = PathBuf::from("C:\\src\\d");
    let file = dir.join("n.txt");
    src.mark_as_dir(dir.clone());
    src.set_directory_listing(
        dir.clone(),
        vec![FileItem::new(
            "n.txt".to_string(),
            file.clone(),
            FileType::File,
            1,
            None,
            0,
        )],
    );
    src.set_read_data(file, b"x".to_vec());

    copy_to_local(vec![dir], Arc::new(src), dest.path());

    assert_eq!(
        zone_identifier::read(&dest.path().join("d").join("n.txt")),
        Some(ZoneId::Internet)
    );
    assert_eq!(zone_identifier::read(&dest.path().join("d")), None);
}

/// Writing the stream bumps the file's LastWriteTime, so the mark must be written before the
/// source's modification time is restored. Fails when: the mark is written after the time restore.
#[test]
fn copy_keeps_the_source_modified_time_after_marking() {
    let dest = TempDir::new().unwrap();
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let src = source_with_file("C:\\src\\a.txt", b"x").item_last_modified(past);

    copy_to_local(
        vec![PathBuf::from("C:\\src\\a.txt")],
        Arc::new(src),
        dest.path(),
    );

    let target = dest.path().join("a.txt");
    assert_eq!(zone_identifier::read(&target), Some(ZoneId::Internet));
    let modified = std::fs::metadata(&target).unwrap().modified().unwrap();
    let diff = modified
        .duration_since(past)
        .unwrap_or_else(|e| e.duration());
    assert!(
        diff < std::time::Duration::from_secs(2),
        "the modified time was not kept: {modified:?} vs {past:?}"
    );
}

/// A file carried out of a marked archive carries the archive's zone, not a hard-coded Internet.
#[test]
fn copy_out_of_marked_archive_carries_its_zone() {
    use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
    use crate::infrastructure::zip_provider::ZipArchiveProvider;
    use std::io::Write;

    let work = TempDir::new().unwrap();
    let zip_path = work.path().join("a.zip");
    {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let options = zip::write::FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a.txt", options).unwrap();
        zip.write_all(b"x").unwrap();
        zip.finish().unwrap();
    }
    zone_identifier::write(&zip_path, ZoneId::Trusted).unwrap();
    let archive_fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
        zip_path,
        Arc::new(ZipArchiveProvider::default()),
    ));
    let dest = TempDir::new().unwrap();

    copy_to_local(vec![PathBuf::from("a.txt")], archive_fs, dest.path());

    assert_eq!(
        zone_identifier::read(&dest.path().join("a.txt")),
        Some(ZoneId::Trusted)
    );
}

/// Holds the `Zone.Identifier` stream of `file` open with delete sharing only, so a later write of
/// the mark fails with a sharing violation (the same technique as the Open fetch's test, #2896).
/// The body stream stays writable — sharing is per stream.
fn hold_zone_stream(file: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_DELETE: u32 = 0x4;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(FILE_SHARE_DELETE)
        .open(format!("{}:Zone.Identifier", file.display()))
        .expect("hold the mark stream")
}

/// The mark is best effort (#3213): a destination that cannot take it (FAT, a share without
/// streams) must still get the file. Fails when: a failure to write the mark fails the copy.
#[test]
fn copy_succeeds_when_the_mark_cannot_be_written() {
    let dest = TempDir::new().unwrap();
    let target = dest.path().join("a.txt");
    std::fs::write(&target, b"old").unwrap();
    let holder = hold_zone_stream(&target);
    let src = source_with_file(r"C:\src\a.txt", b"new");

    // `copy_to_local` answers the conflict with Overwrite and asserts the copy succeeded.
    copy_to_local(
        vec![PathBuf::from(r"C:\src\a.txt")],
        Arc::new(src),
        dest.path(),
    );

    drop(holder);
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
}

/// An unmarked source overwriting a marked destination must not leave the old mark on the new
/// content (truncation keeps named streams; PR#3237 review). Fails when: the old mark is not
/// removed on overwrite.
#[test]
fn copy_overwriting_with_an_unmarked_source_removes_the_old_mark() {
    let dest = TempDir::new().unwrap();
    let target = dest.path().join("a.txt");
    std::fs::write(&target, b"old").unwrap();
    zone_identifier::write(&target, ZoneId::Internet).unwrap();
    let src = source_with_file(r"C:\src\a.txt", b"new").with_fetched_copy_zone(None);

    copy_to_local(
        vec![PathBuf::from(r"C:\src\a.txt")],
        Arc::new(src),
        dest.path(),
    );

    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert_eq!(zone_identifier::read(&target), None);
}
