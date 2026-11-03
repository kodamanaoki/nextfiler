//! Confirms with real files that split → join is **byte-identical to the original file** (the
//! acceptance criterion of #868).
//!
//! The unit tests (`src/application/file_split.rs`) check "names, counts, progress and cleanup
//! according to the convention" on `MockFileSystem`, but the written bytes do not flow to the
//! reading side, so they **cannot see the round trip itself**. Here the round trip is done on a
//! real file system (`LocalFileSystem` + `tempfile`), and the match is confirmed for each way of
//! drawing boundaries (a remainder, exactly divisible, fits in 1 part, empty, chunk boundary).

use nextfiler::application::file_split::{join_files, split_file};
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use tempfile::TempDir;

/// Deterministic content whose repetition is not short. It contains every byte value, so
/// mixing up the joining order of the parts always fails.
fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

/// Splits a file of `len` bytes by `part_size`, and returns the bytes joined back.
fn round_trip(len: usize, part_size: u64) -> (Vec<u8>, Vec<u8>, usize) {
    let fs = LocalFileSystem::new();
    let dir = TempDir::new().expect("can create a temporary folder");
    let dir_path = dir.path();
    let name = "payload.bin";
    let src = dir_path.join(name);
    let data = payload(len);
    std::fs::write(&src, &data).expect("can write the original file");

    let parts = split_file(
        &fs,
        &src,
        name,
        dir_path,
        data.len() as u64,
        part_size,
        "test",
        None,
        None,
    )
    .expect("can split");

    // Merely splitting does not remove the original file (a copy, not a move).
    assert!(src.exists(), "the original file remains");

    // To use as the input of the join, the original file is set aside (the output names collide).
    let stash = dir_path.join("original.saved");
    std::fs::rename(&src, &stash).expect("can set aside the original file");

    let first_name = parts[0]
        .file_name()
        .and_then(|n| n.to_str())
        .expect("can read the part name")
        .to_string();
    let joined = join_files(&fs, &first_name, dir_path, name, None, None).expect("can join");

    let restored = std::fs::read(&joined).expect("can read the joined result");
    (data, restored, parts.len())
}

#[test]
fn a_split_followed_by_a_join_restores_the_original_bytes() {
    // (original size, part size, expected number of parts). Covers both inside and outside the
    // chunk (64 KiB), and both the case where the part boundary aligns with the chunk boundary and
    // the case where it does not.
    let cases: &[(usize, u64, usize)] = &[
        // A remainder appears.
        (2500, 1000, 3),
        // Exactly divisible (no extra empty part is made).
        (2048, 1024, 2),
        // Fits in 1 part.
        (500, 4096, 1),
        // An empty file. One 0-byte part is made, and the join returns it to empty.
        (0, 4096, 1),
        // The part is larger than the read/write chunk (64 KiB).
        (400_000, 150_000, 3),
        // The part size exactly matches the chunk boundary.
        (200_000, 65_536, 4),
        // The part size is smaller than the chunk (one read spans several parts).
        (200_000, 1000, 200),
    ];

    for (len, part_size, expected_parts) in cases.iter().copied() {
        let (original, restored, parts) = round_trip(len, part_size);
        assert_eq!(
            parts, expected_parts,
            "number of parts when dividing size {len} by part size {part_size}"
        );
        assert_eq!(
            restored.len(),
            original.len(),
            "size {len} / part {part_size}: the length matches"
        );
        assert!(
            restored == original,
            "size {len} / part {part_size}: the content is byte-identical"
        );
    }
}

/// Even when the sequence number exceeds 3 digits, generation and parsing work by the same
/// convention (`.999` → `.1000`).
#[test]
fn the_sequence_keeps_working_past_three_digits() {
    let (original, restored, parts) = round_trip(1005, 1);
    assert_eq!(
        parts, 1005,
        "1 byte each, so the same count as the input size"
    );
    assert_eq!(restored, original);
}
