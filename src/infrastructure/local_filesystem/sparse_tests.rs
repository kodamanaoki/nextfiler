//! Keeping a sparse file sparse through a local copy / move / duplicate (#3377).
//!
//! The sparse files are made in a temp dir on NTFS (no administrator rights needed). Each has one
//! 64 KiB run of data in the middle of 8 MiB, so the source has exactly one allocated range and
//! two gaps. What has to hold at the destination: the sparse mark, the same allocated range, the
//! same bytes and the same modification time.

use super::sparse::{self, SparseSnapshot, Untouched};
use super::transfer;
use crate::infrastructure::com_scope::ComScope;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_SPARSE;

const LEN: u64 = 8 * 1024 * 1024;
const DATA_AT: u64 = 4 * 1024 * 1024;
const DATA_LEN: usize = 64 * 1024;
const SPARSE_ATTRIBUTE: u32 = 0x200;

/// Writes an 8 MiB sparse file with 64 KiB of data in the middle.
fn make_sparse(path: &Path) {
    let mut file = File::create(path).expect("create");
    let mut returned = 0u32;
    // SAFETY: the handle belongs to `file`, which outlives the call.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .expect("FSCTL_SET_SPARSE");
    file.set_len(LEN).expect("set_len");
    file.seek(SeekFrom::Start(DATA_AT)).expect("seek");
    let data: Vec<u8> = (0..DATA_LEN).map(|i| (i % 251) as u8 + 1).collect();
    file.write_all(&data).expect("write");
}

fn is_sparse(path: &Path) -> bool {
    std::fs::metadata(path).expect("metadata").file_attributes() & SPARSE_ATTRIBUTE != 0
}

/// Asserts that `dest` is a sparse copy of `src`: the mark, the ranges, the bytes, the time.
fn assert_sparse_copy(src_snapshot: &SparseSnapshot, src_bytes: &[u8], dest: &Path) {
    assert!(is_sparse(dest), "{dest:?} must stay sparse");
    let dest_snapshot = sparse::snapshot(dest).expect("the destination can be noted");
    assert_eq!(
        dest_snapshot.allocated, src_snapshot.allocated,
        "{dest:?} must allocate only what the source allocates"
    );
    assert_eq!(
        dest_snapshot.modified, src_snapshot.modified,
        "punching the holes must not change the modification time of {dest:?}"
    );
    assert!(
        std::fs::read(dest).expect("read") == src_bytes,
        "{dest:?} must hold the same bytes"
    );
}

/// `path` over `\\localhost\C$\…`, which the shell treats as another volume. `None` where the
/// administrative share cannot be reached.
fn over_the_share(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let (drive, rest) = text.split_once(":\\")?;
    let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    if !share.is_dir() {
        eprintln!("skipped: the administrative share cannot be reached");
        return None;
    }
    Some(share)
}

struct Fixture {
    root: tempfile::TempDir,
    _com: ComScope,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir(root.path().join("s")).expect("source");
        std::fs::create_dir(root.path().join("d")).expect("destination");
        Self {
            root,
            _com: ComScope::new(),
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// The destination, directly and over the administrative share.
    fn destinations(&self) -> Vec<PathBuf> {
        let mut found = vec![self.at("d")];
        found.extend(over_the_share(&self.at("d")));
        found
    }
}

#[test]
fn holes_are_the_gaps_between_allocated_ranges() {
    assert_eq!(sparse::holes(&[], 100), vec![(0, 100)], "nothing allocated");
    assert_eq!(sparse::holes(&[(0, 100)], 100), vec![], "all allocated");
    assert_eq!(
        sparse::holes(&[(10, 20), (50, 10)], 100),
        vec![(0, 10), (30, 50), (60, 100)],
        "a gap at the start, between and at the end"
    );
    assert_eq!(
        sparse::holes(&[(0, 30), (30, 70)], 100),
        vec![],
        "touching ranges leave no gap"
    );
    assert_eq!(
        sparse::holes(&[(90, 64)], 100),
        vec![(0, 90)],
        "a range past the end does not reach beyond it"
    );
    assert_eq!(sparse::holes(&[], 0), vec![], "an empty file");
}

#[test]
fn only_the_gaps_both_snapshots_have_are_common() {
    assert_eq!(
        sparse::common(&[(0, 50), (60, 100)], &[(0, 40), (70, 100)]),
        vec![(0, 40), (70, 100)]
    );
    assert_eq!(
        sparse::common(&[(0, 100)], &[(10, 20), (30, 40)]),
        vec![(10, 20), (30, 40)]
    );
    assert_eq!(
        sparse::common(&[(0, 10)], &[(10, 20)]),
        vec![],
        "touching only"
    );
    assert_eq!(sparse::common(&[], &[(0, 10)]), vec![]);
}

#[test]
fn copy_keeps_a_sparse_file_sparse() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("the source is sparse");
    assert_eq!(before.allocated.len(), 1, "the fixture has one run of data");
    let bytes = std::fs::read(&src).expect("read");

    for dest in fx.destinations() {
        transfer::copy_items(
            std::slice::from_ref(&src),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::default(),
        )
        .expect("copy");
        assert_sparse_copy(&before, &bytes, &dest.join("disk.bin"));
        std::fs::remove_file(dest.join("disk.bin")).expect("clean");
    }
}

#[test]
fn copy_keeps_sparse_files_inside_a_folder_sparse() {
    let fx = Fixture::new();
    let deep = fx.at(r"s\box\inner");
    std::fs::create_dir_all(&deep).expect("folders");
    make_sparse(&deep.join("disk.bin"));
    std::fs::write(fx.at(r"s\box\plain.txt"), b"plain").expect("write");
    let before = sparse::snapshot(&deep.join("disk.bin")).expect("sparse");
    let bytes = std::fs::read(deep.join("disk.bin")).expect("read");

    for dest in fx.destinations() {
        transfer::copy_items(
            &[fx.at(r"s\box")],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::default(),
        )
        .expect("copy");
        assert_sparse_copy(&before, &bytes, &dest.join(r"box\inner\disk.bin"));
        assert!(
            !is_sparse(&dest.join(r"box\plain.txt")),
            "an ordinary file next to it stays as it was"
        );
        std::fs::remove_dir_all(dest.join("box")).expect("clean");
    }
}

/// In a move to another volume the source is gone when `PostMoveItem` arrives (measured), so the
/// ranges have to come from the note taken at `PreMoveItem`.
#[test]
fn move_to_another_volume_keeps_a_sparse_file_sparse() {
    let fx = Fixture::new();
    let Some(dest) = over_the_share(&fx.at("d")) else {
        return;
    };
    let folder = fx.at(r"s\box");
    std::fs::create_dir(&folder).expect("folder");
    make_sparse(&folder.join("disk.bin"));
    let top = fx.at(r"s\top.bin");
    make_sparse(&top);
    let before = sparse::snapshot(&top).expect("sparse");
    let bytes = std::fs::read(&top).expect("read");

    transfer::move_items(
        &[top.clone(), folder.clone()],
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::default(),
    )
    .expect("move");
    assert!(!top.exists() && !folder.exists(), "the sources are moved");
    // Both files were made the same way, so they have the same ranges and bytes; only the time
    // can differ.
    assert_sparse_copy(&before, &bytes, &dest.join("top.bin"));
    let inner = dest.join(r"box\disk.bin");
    assert!(
        is_sparse(&inner),
        "a sparse file inside a moved folder stays sparse"
    );
    assert_eq!(
        sparse::snapshot(&inner).expect("sparse").allocated,
        before.allocated
    );
    assert!(std::fs::read(&inner).expect("read") == bytes);
}

#[test]
fn duplicate_keeps_a_sparse_file_sparse() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let bytes = std::fs::read(&src).expect("read");

    let (made, result) = transfer::duplicate_item(&src, "disk - copy.bin", None, None);
    result.expect("duplicate");
    let made = made.expect("the duplicate is reported");
    assert_sparse_copy(&before, &bytes, &made);
}

/// A file that only holds zeros, without the sparse mark, is copied as it is: the zeros are data
/// the user wrote, not gaps.
#[test]
fn a_plain_file_is_not_made_sparse() {
    let fx = Fixture::new();
    let src = fx.at(r"s\zeros.bin");
    std::fs::write(&src, vec![0u8; 1024 * 1024]).expect("write");
    assert!(
        sparse::snapshot(&src).is_none(),
        "an ordinary file is not noted"
    );

    for dest in fx.destinations() {
        transfer::copy_items(
            std::slice::from_ref(&src),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::default(),
        )
        .expect("copy");
        assert!(!is_sparse(&dest.join("zeros.bin")), "{dest:?}");
        std::fs::remove_file(dest.join("zeros.bin")).expect("clean");
    }
}

/// Zeroing must never hit data: a destination that is not the copy of the noted source, or a
/// source that changed after it was noted, is left as it is.
#[test]
fn a_destination_unlike_the_note_is_left_alone() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    // A full copy of the same bytes, as the shell makes it, but with a time of its own.
    let dest = fx.at(r"d\disk.bin");
    std::fs::copy(&src, &dest).expect("copy");
    OpenOptions::new()
        .write(true)
        .open(&dest)
        .expect("open")
        .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .expect("set time");
    let full = std::fs::read(&dest).expect("read");

    assert_eq!(
        sparse::restore_holes(&before, None, &dest).expect("no I/O error"),
        Err(Untouched::Changed),
        "another modification time"
    );
    assert!(!is_sparse(&dest));

    let changed = SparseSnapshot {
        modified: before.modified + 1,
        ..before.clone()
    };
    assert_eq!(
        sparse::restore_holes(&before, Some(&changed), &dest).expect("no I/O error"),
        Err(Untouched::Changed),
        "the source changed during the copy"
    );
    assert!(!is_sparse(&dest));
    assert!(
        std::fs::read(&dest).expect("read") == full,
        "nothing was zeroed"
    );
}

/// The same source and destination, but with the noted time given to the destination: the holes
/// are punched, which is the positive control of the test above.
#[test]
fn a_destination_like_the_note_gets_its_holes_back() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let bytes = std::fs::read(&src).expect("read");
    let dest = fx.at(r"d\disk.bin");
    std::fs::copy(&src, &dest).expect("copy");
    let src_time = std::fs::metadata(&src)
        .expect("metadata")
        .modified()
        .expect("time");
    OpenOptions::new()
        .write(true)
        .open(&dest)
        .expect("open")
        .set_modified(src_time)
        .expect("set time");
    assert!(!is_sparse(&dest), "std::fs::copy writes every byte");

    assert_eq!(
        sparse::restore_holes(&before, Some(&before), &dest).expect("no I/O error"),
        Ok(())
    );
    assert_sparse_copy(&before, &bytes, &dest);
}

/// More allocated ranges than one query returns (512), as in a virtual disk or a database file.
/// If the ranges after the first answer were lost, they would be taken for gaps and the data in
/// them zeroed at the destination.
#[test]
fn a_file_with_more_ranges_than_one_query_keeps_all_its_data() {
    const STRIDE: u64 = 128 * 1024;
    const RUNS: u64 = 600;
    let fx = Fixture::new();
    let src = fx.at(r"s\many.bin");
    {
        let mut file = File::create(&src).expect("create");
        let mut returned = 0u32;
        // SAFETY: the handle belongs to `file`, which outlives the call.
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_SET_SPARSE,
                None,
                0,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }
        .expect("FSCTL_SET_SPARSE");
        file.set_len(STRIDE * RUNS).expect("set_len");
        for run in 0..RUNS {
            file.seek(SeekFrom::Start(run * STRIDE)).expect("seek");
            file.write_all(&[(run % 255) as u8 + 1; 4096])
                .expect("write");
        }
    }
    let before = sparse::snapshot(&src).expect("sparse");
    assert!(
        before.allocated.len() > 512,
        "the fixture must need more than one query: {} ranges",
        before.allocated.len()
    );
    let bytes = std::fs::read(&src).expect("read");

    transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.at("d"),
        None,
        None,
        None,
        transfer::ConflictHandling::default(),
    )
    .expect("copy");
    assert_sparse_copy(&before, &bytes, &fx.at(r"d\many.bin"));
}

/// A sparse file without gaps still copies as a sparse file (review P3 of PR#3432): an empty file
/// marked sparse, and one whose every range holds data.
#[test]
fn a_sparse_file_without_holes_stays_sparse() {
    let fx = Fixture::new();
    let empty = fx.at(r"s\empty.bin");
    let full = fx.at(r"s\full.bin");
    for (path, data) in [(&empty, Vec::new()), (&full, vec![7u8; 128 * 1024])] {
        let mut file = File::create(path).expect("create");
        let mut returned = 0u32;
        // SAFETY: the handle belongs to `file`, which outlives the call.
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_SET_SPARSE,
                None,
                0,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }
        .expect("FSCTL_SET_SPARSE");
        file.write_all(&data).expect("write");
    }
    let full_note = sparse::snapshot(&full).expect("sparse");
    assert!(
        sparse::holes(&full_note.allocated, full_note.len).is_empty(),
        "the fixture has no gap"
    );

    for dest in fx.destinations() {
        transfer::copy_items(
            &[empty.clone(), full.clone()],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::default(),
        )
        .expect("copy");
        for name in ["empty.bin", "full.bin"] {
            assert!(
                is_sparse(&dest.join(name)),
                "{dest:?}\\{name} keeps the mark"
            );
            std::fs::remove_file(dest.join(name)).expect("clean");
        }
    }
}

/// The source is held without write sharing from the note until its copy has been punched, so
/// the noted ranges are what the copy read even if a writer would keep the modification time
/// (review P2 of PR#3432). A source someone already writes to is not noted.
#[test]
fn a_noted_source_cannot_be_written_until_it_is_let_go() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);

    let held = sparse::hold(&src, sparse::Hold::Copy).expect("a sparse file is held");
    let err = OpenOptions::new()
        .write(true)
        .open(&src)
        .expect_err("no writer while it is held");
    assert_eq!(err.raw_os_error(), Some(32), "a sharing violation: {err}");
    assert!(
        std::fs::read(&src).is_ok(),
        "readers (the shell's copy) are still let in"
    );
    // A copy's source cannot be swapped: neither it nor its folder can be renamed away.
    assert!(
        std::fs::rename(&src, fx.at(r"s\away.bin")).is_err(),
        "the held file cannot be renamed"
    );
    assert!(
        std::fs::rename(fx.at("s"), fx.at("s2")).is_err(),
        "nor its folder"
    );
    drop(held);
    let writer = OpenOptions::new()
        .write(true)
        .open(&src)
        .expect("a writer once it is let go");

    assert!(
        sparse::hold(&src, sparse::Hold::Copy).is_none(),
        "a source open for writing is not noted"
    );
    drop(writer);
}

/// A move within a volume is a rename, which needs delete sharing from every open handle. The
/// source held between `PreMoveItem` and `PostMoveItem` must not get in its way.
#[test]
fn a_move_within_the_volume_is_not_blocked_by_the_held_source() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let bytes = std::fs::read(&src).expect("read");

    transfer::move_items(
        std::slice::from_ref(&src),
        &fx.at("d"),
        None,
        None,
        None,
        transfer::ConflictHandling::default(),
    )
    .expect("move");
    assert!(!src.exists(), "the source is moved");
    assert_sparse_copy(&before, &bytes, &fx.at(r"d\disk.bin"));
}

/// A move holds its source with delete sharing, so another file can take its path before the
/// shell reads it (review of PR#3432). Without a second look at the source, the destination's
/// gaps are read back: data in a noted gap, with the size and modification time unchanged,
/// leaves the destination alone.
#[test]
fn a_moved_destination_with_data_in_a_noted_gap_is_left_alone() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let dest = fx.at(r"d\disk.bin");
    std::fs::copy(&src, &dest).expect("copy");
    let src_time = std::fs::metadata(&src)
        .expect("metadata")
        .modified()
        .expect("time");
    {
        let mut file = OpenOptions::new().write(true).open(&dest).expect("open");
        file.seek(SeekFrom::Start(1024)).expect("seek");
        file.write_all(b"data in a gap").expect("write");
        file.set_modified(src_time).expect("keep the time");
    }
    let written = std::fs::read(&dest).expect("read");

    assert_eq!(
        sparse::restore_holes(&before, None, &dest).expect("no I/O error"),
        Err(Untouched::Changed)
    );
    assert!(!is_sparse(&dest));
    assert!(
        std::fs::read(&dest).expect("read") == written,
        "nothing was zeroed"
    );
}

/// A destination someone else still has open when it is to be punched is waited for, and the
/// other opener may be a writer that puts data into a gap and keeps the size and time (review
/// P2 of PR#3432). Even for a copy, whose note can otherwise be trusted, such a destination is
/// read back and left alone.
///
/// The writer acts inside the first wait, i.e. right after the open met the sharing violation,
/// so the test does not depend on thread timing (review of PR#3432).
#[test]
fn a_destination_written_while_it_was_waited_for_is_left_alone() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let dest = fx.at(r"d\disk.bin");
    std::fs::copy(&src, &dest).expect("copy");
    let src_time = std::fs::metadata(&src)
        .expect("metadata")
        .modified()
        .expect("time");

    // Open for writing, so the first attempt to open `dest` for punching is a sharing violation.
    let mut writer = Some(OpenOptions::new().write(true).open(&dest).expect("open"));
    let mut waits = 0;
    let result = sparse::restore_holes_waiting(&before, Some(&before), &dest, &mut || {
        waits += 1;
        if let Some(mut file) = writer.take() {
            file.seek(SeekFrom::Start(1024)).expect("seek");
            file.write_all(b"data in a gap").expect("write");
            file.set_modified(src_time).expect("keep the time");
        }
    })
    .expect("no I/O error");

    assert_eq!(waits, 1, "the open met exactly one sharing violation");
    assert_eq!(result, Err(Untouched::Changed));
    assert!(!is_sparse(&dest));
    let bytes = std::fs::read(&dest).expect("read");
    assert_eq!(
        &bytes[1024..1024 + 13],
        b"data in a gap",
        "nothing was zeroed"
    );
}

/// The positive control of the test above: waited for, but the gaps still hold only zeros, so
/// the destination is punched.
#[test]
fn a_destination_released_unchanged_after_a_wait_gets_its_holes_back() {
    let fx = Fixture::new();
    let src = fx.at(r"s\disk.bin");
    make_sparse(&src);
    let before = sparse::snapshot(&src).expect("sparse");
    let bytes = std::fs::read(&src).expect("read");
    let dest = fx.at(r"d\disk.bin");
    std::fs::copy(&src, &dest).expect("copy");

    let mut holder = Some(OpenOptions::new().write(true).open(&dest).expect("open"));
    let result = sparse::restore_holes_waiting(&before, Some(&before), &dest, &mut || {
        holder.take();
    })
    .expect("no I/O error");

    assert_eq!(result, Ok(()));
    assert_sparse_copy(&before, &bytes, &dest);
}
