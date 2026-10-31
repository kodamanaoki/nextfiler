//! Tests of splitting and joining (#2800) on an FS that cannot write unless the read is closed
//! (WPD).
//!
//! `BusyDeviceFs` refuses `open_write` / `rename` while a reader is alive, as if BUSY,
//! and records the number of living readers and the size hint at the time of `open_write`.

use super::*;
use crate::domain::file_system::FileItem;
use crate::tests::mocks::{BusyDeviceFs, CallLog, MockFileSystem};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

const DIR: &str = "C:/work";

fn file_item(name: &str, size: u64) -> FileItem {
    FileItem::new(
        name.to_string(),
        PathBuf::from(format!("{DIR}/{name}")),
        FileType::File,
        size,
        None,
        0,
    )
}

fn payload(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i % 251) as u8).collect()
}

/// A BUSY device that holds the content of `files` and puts `(name, size shown in the list)` in the
/// list.
fn busy_fs(files: &[(&str, Vec<u8>, u64)], needs_closed: bool) -> BusyDeviceFs {
    let inner = MockFileSystem::new(vec![DIR]);
    let mut listing = Vec::new();
    for (name, data, listed_size) in files {
        inner.set_read_data(PathBuf::from(format!("{DIR}/{name}")), data.clone());
        listing.push(file_item(name, *listed_size));
    }
    inner.set_directory_listing(PathBuf::from(DIR), listing);
    let mut fs = BusyDeviceFs::new(inner, needs_closed, Arc::new(AtomicUsize::new(0)));
    // Joining reads the parts after opening the output, so BUSY in that direction is reproduced
    // too.
    fs.busy_while_writing = true;
    fs
}

/// The targets of deletions (both recycle bin and permanent) that reached the inner mock.
fn deletions(fs: &BusyDeviceFs) -> Vec<Vec<PathBuf>> {
    deletions_of(&fs.inner)
}

fn deletions_of(fs: &MockFileSystem) -> Vec<Vec<PathBuf>> {
    fs.get_calls()
        .into_iter()
        .filter_map(|c| match c {
            CallLog::DeleteItems(paths) | CallLog::DeleteItemsPermanently(paths) => Some(paths),
            _ => None,
        })
        .collect()
}

fn split(fs: &BusyDeviceFs, listed: u64, part_size: u64) -> Result<Vec<PathBuf>, AppError> {
    split_file(
        fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        listed,
        part_size,
        "size",
        None,
        None,
    )
}

fn join(fs: &BusyDeviceFs) -> Result<PathBuf, AppError> {
    join_files(fs, "data.bin.001", Path::new(DIR), "data.bin", None, None)
}

/// The content divided into 3 parts (1000 / 1000 / 500).
fn parts_of(data: &[u8]) -> Vec<(&'static str, Vec<u8>, u64)> {
    ["data.bin.001", "data.bin.002", "data.bin.003"]
        .into_iter()
        .zip(data.chunks(1000))
        .map(|(name, chunk)| (name, chunk.to_vec(), chunk.len() as u64))
        .collect()
}

/// Splitting opens the write of every part after closing the read of the source. The content is as
/// before. Condition to fail: writing the parts while reading the source (it fails with BUSY / the
/// living count is not 0).
#[test]
fn split_on_busy_device_closes_source_before_each_part() {
    let data = payload(2500);
    let fs = busy_fs(&[("data.bin", data.clone(), 2500)], true);

    let parts = split(&fs, 2500, 1000).expect("Can split even on a BUSY device");

    assert_eq!(parts.len(), 3);
    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0, 0, 0]);
    let written: Vec<u8> = parts
        .iter()
        .flat_map(|p| fs.inner.get_write_data(p).expect("Parts were written"))
        .collect();
    assert_eq!(written, data);
}

/// Joining opens the write of the output after closing the read of all the parts. The content is as
/// before. Condition to fail: reading the parts with the output kept open.
#[test]
fn join_on_busy_device_reads_all_parts_before_writing() {
    let data = payload(2500);
    let fs = busy_fs(&parts_of(&data), true);

    let out = join(&fs).expect("Can join even on a BUSY device");

    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0]);
    assert_eq!(fs.inner.get_write_data(&out).expect("output"), data);
}

/// A split that read through declares the length actually written to each part (the last fraction
/// too). Condition to fail: declaring `part_size` for the last part (WPD does not finalize if
/// shorter than declared).
#[test]
fn split_hints_exact_part_lengths_when_spooled() {
    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);

    split(&fs, 2500, 1000).expect("Splitting works");

    assert_eq!(
        *fs.size_hints.lock().unwrap(),
        vec![Some(1000), Some(1000), Some(500)]
    );
}

/// A join that read through declares the real length read through even if the size of the list is 0.
/// Condition to fail: declaring the total of the list (0).
#[test]
fn join_hints_spooled_length_even_when_listing_says_zero() {
    let data = payload(2500);
    let parts: Vec<_> = parts_of(&data)
        .into_iter()
        .map(|(name, bytes, _)| (name, bytes, 0))
        .collect();
    let fs = busy_fs(&parts, true);

    join(&fs).expect("Joining works");

    assert_eq!(*fs.size_hints.lock().unwrap(), vec![Some(2500)]);
}

/// Even if the list says 0 bytes, the part names are confirmed all at once with the real length
/// read through. Condition to fail: confirming only the `.001` estimated from the size of the list,
/// and noticing the collision after writing partway.
#[test]
fn split_rechecks_names_when_spooled_length_exceeds_listing() {
    let fs = busy_fs(
        &[
            ("data.bin", payload(2500), 0),
            ("data.bin.003", b"old".to_vec(), 3),
        ],
        true,
    );

    let err = split(&fs, 0, 1000).expect_err("Collides with the existing .003");

    assert!(matches!(err, AppError::AlreadyExists(ref name) if name == "data.bin.003"));
    assert!(
        fs.alive_at_open_write.lock().unwrap().is_empty(),
        "Not a single part has been started writing"
    );
}

/// An FS that can write without closing the read keeps writing while reading as before (no
/// temporary file is used). Condition to fail: reading through even an FS without the flag (local,
/// cloud).
#[test]
fn fs_without_flag_still_streams() {
    let data = payload(2500);
    let mut fs = busy_fs(&[("data.bin", data.clone(), 2500)], false);
    fs.busy_while_reading = false;
    fs.busy_while_writing = false;
    split(&fs, 2500, 1000).expect("Splitting works");
    assert!(
        fs.alive_at_open_write
            .lock()
            .unwrap()
            .iter()
            .all(|&n| n == 1),
        "The read of the source is open when writing a part: {:?}",
        fs.alive_at_open_write.lock().unwrap()
    );
    assert_eq!(
        *fs.size_hints.lock().unwrap(),
        vec![Some(1000), Some(1000), Some(1000)],
        "The declaration of the route that does not read through is not changed"
    );

    let mut fs = busy_fs(&parts_of(&data), false);
    fs.busy_while_reading = false;
    fs.busy_while_writing = false;
    join(&fs).expect("Joining works");
    // At the moment the output is opened, the parts have not yet been read (the form that writes
    // while reading reads after opening).
    assert_eq!(*fs.alive_at_open_write.lock().unwrap(), vec![0]);
    assert_eq!(*fs.size_hints.lock().unwrap(), vec![Some(2500)]);
}

/// Canceling in the middle of reading through stops with `OperationCancelled`, starts writing
/// nothing, and deletes nothing. Condition to fail: reading through and writing without looking at
/// the cancellation / turning into another error / the cleanup deleting an output name that has not
/// been made yet (permanently deleting a same name that someone else placed after the enumeration.
/// #2800 self-review).
#[test]
fn cancel_while_spooling_leaves_nothing() {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut fs = busy_fs(&[("data.bin", payload(100_000), 100_000)], true);
    fs.cancel_on_read = Some(cancel.clone());
    let err = split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        100_000,
        1000,
        "1000",
        None,
        Some(&cancel),
    )
    .expect_err("It is canceled");
    assert!(matches!(err, AppError::OperationCancelled));
    assert!(fs.alive_at_open_write.lock().unwrap().is_empty());
    assert!(
        deletions(&fs).is_empty(),
        "Deleted something that was not made: {:?}",
        deletions(&fs)
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let mut fs = busy_fs(&parts_of(&payload(2500)), true);
    fs.cancel_on_read = Some(cancel.clone());
    let err = join_files(
        &fs,
        "data.bin.001",
        Path::new(DIR),
        "data.bin",
        None,
        Some(&cancel),
    )
    .expect_err("It is canceled");
    assert!(matches!(err, AppError::OperationCancelled));
    assert!(fs.alive_at_open_write.lock().unwrap().is_empty());
    assert!(
        deletions(&fs).is_empty(),
        "Deleted something that was not made: {:?}",
        deletions(&fs)
    );
}

/// The progress increases monotonically from the reading through (first half) to the writing
/// (second half), and reaches the denominator at the end. Condition to fail: the byte count goes
/// back to 0 when the writing begins / the completion does not reach the denominator.
#[test]
fn spooled_progress_is_monotonic_and_reaches_the_totals() {
    type Sample = (usize, u64, usize, u64);
    let check = |samples: &[Sample]| {
        assert!(
            samples
                .windows(2)
                .all(|w| w[1].1 >= w[0].1 && w[1].0 >= w[0].0),
            "Not monotonic: {samples:?}"
        );
        let last = samples.last().expect("Progress was reported");
        assert_eq!(
            (last.0, last.1),
            (last.2, last.3),
            "The completion reaches the denominator: {last:?}"
        );
        assert_eq!(last.3, 5000, "The denominator is twice the real length");
    };
    let log = Arc::new(std::sync::Mutex::new(Vec::<Sample>::new()));
    let sink = log.clone();
    let progress = move |i: ProgressInfo| {
        sink.lock().unwrap().push((
            i.processed_items,
            i.processed_bytes,
            i.total_items,
            i.total_bytes,
        ))
    };

    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);
    split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        2500,
        1000,
        "1000",
        Some(&progress),
        None,
    )
    .expect("Splitting works");
    check(&std::mem::take(&mut *log.lock().unwrap()));

    let fs = busy_fs(&parts_of(&payload(2500)), true);
    join_files(
        &fs,
        "data.bin.001",
        Path::new(DIR),
        "data.bin",
        Some(&progress),
        None,
    )
    .expect("Joining works");
    check(&log.lock().unwrap());
}

/// If the `open_write` of the output / a part is refused, that name is not deleted (it did not make
/// the entity itself). Condition to fail: sending a name that could not be written to the cleanup.
#[test]
fn rejected_open_write_deletes_nothing() {
    // A device that refuses writing even when no read is open (`alive` is set to 1 from outside
    // beforehand).
    let fs = busy_fs(&parts_of(&payload(2500)), false);
    fs.alive.store(1, Ordering::SeqCst);
    join(&fs).expect_err("The writing of the output is refused");
    assert!(deletions(&fs).is_empty(), "{:?}", deletions(&fs));

    let fs = busy_fs(&[("data.bin", payload(2500), 2500)], true);
    fs.alive.store(1, Ordering::SeqCst);
    split(&fs, 2500, 1000).expect_err("The writing of a part is refused");
    assert!(deletions(&fs).is_empty(), "{:?}", deletions(&fs));
}

/// On an FS that creates the entity first (Google Drive / Box), even if `open_write` is refused,
/// the container that `create_file` made is what it made itself, so it is deleted by the cleanup.
/// Condition to fail: narrowing the cleanup targets to only "after `open_write` passed", leaving an
/// empty container (the next split / join gets `AlreadyExists` for the same name).
#[test]
fn rejected_open_write_still_deletes_what_create_file_made() {
    let data = payload(2500);
    let fs = MockFileSystem::new(vec![DIR]).with_flat_id_children(DIR, vec!["data.bin"]);
    fs.set_read_data(PathBuf::from("C:/work/data.bin"), data.clone());
    fs.set_directory_listing(PathBuf::from(DIR), vec![file_item("data.bin", 2500)]);
    *fs.open_write_fail.lock().unwrap() = true;
    split_file(
        &fs,
        Path::new("C:/work/data.bin"),
        "data.bin",
        Path::new(DIR),
        2500,
        1000,
        "1000",
        None,
        None,
    )
    .expect_err("The writing of a part is refused");
    assert_eq!(
        deletions_of(&fs),
        vec![vec![PathBuf::from("C:/work/data.bin.001")]],
        "The container that was made is cleared"
    );

    let parts = parts_of(&data);
    let fs = MockFileSystem::new(vec![DIR])
        .with_flat_id_children(DIR, parts.iter().map(|(name, _, _)| *name).collect());
    let mut listing = Vec::new();
    for (name, bytes, size) in &parts {
        fs.set_read_data(PathBuf::from(format!("{DIR}/{name}")), bytes.clone());
        listing.push(file_item(name, *size));
    }
    fs.set_directory_listing(PathBuf::from(DIR), listing);
    *fs.open_write_fail.lock().unwrap() = true;
    join_files(&fs, "data.bin.001", Path::new(DIR), "data.bin", None, None)
        .expect_err("The writing of the output is refused");
    assert_eq!(
        deletions_of(&fs),
        vec![vec![PathBuf::from("C:/work/data.bin")]],
        "The container that was made is cleared"
    );
}
