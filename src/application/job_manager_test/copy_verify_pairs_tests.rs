//! Collection of the targets of post-copy verification (#1387) — `verify_pairs` of
//! `cross_fs_copy_items`.
//!
//! Only "files whose writing has finished" are pushed, and their landing must be where they were
//! actually written. Skips and converted writes must not get mixed in, so that verification does not
//! go and read a "destination that cannot exist".

use super::super::cross_fs_copy_items;
use crate::application::copy_verify::VerifyPair;
use crate::domain::file_system::{FileItem, FileSystem};
use crate::domain::job_ui::{ConflictResolver, OverwriteChoice};
use crate::tests::mocks::{FixedChoiceDelegate, MockFileSystem};
use std::path::PathBuf;
use std::sync::Arc;

/// Carries `src` → `dest` with `cross_fs_copy_items` and returns the pairs that were pushed.
fn collect_pairs(
    srcs: Vec<PathBuf>,
    src: Arc<MockFileSystem>,
    dest: Arc<MockFileSystem>,
    choice: OverwriteChoice,
) -> Vec<VerifyPair> {
    let src_fs: Arc<dyn FileSystem> = src;
    let dest_fs: Arc<dyn FileSystem> = dest;
    let ui = FixedChoiceDelegate(choice);
    let mut conflict = ConflictResolver::new(&ui, srcs.len() > 1);
    let cell = std::cell::RefCell::new(Vec::new());
    let (_outcomes, _unfinished, result) = cross_fs_copy_items(
        srcs,
        None,
        None,
        src_fs,
        PathBuf::from("C:\\dest"),
        dest_fs,
        &|_| {},
        None,
        &mut conflict,
        false,
        None,
        Some(&cell),
    );
    assert!(result.is_ok(), "the copy should succeed: {result:?}");
    cell.into_inner()
}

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

/// Source: the folder `dir` holding `C:\src\dir\{a,b}.txt`, and a standalone `solo.txt`.
fn source_with_a_folder_and_a_file() -> Arc<MockFileSystem> {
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

/// **All** of the files under the folder and the top-level files are pushed, with their actual
/// landings.
///
/// Fails under a mutation that drops the files under the folder (pushing only the top level), a
/// mutation that drops the `is_root` file, and a mutation that makes the landing something other
/// than the synthetic path. The folder itself is not pushed.
#[test]
fn streaming_copy_collects_verify_pairs_for_descendants() {
    let src = source_with_a_folder_and_a_file();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest"]));

    let mut pairs = collect_pairs(
        vec![
            PathBuf::from("C:\\src\\dir"),
            PathBuf::from("C:\\src\\solo.txt"),
        ],
        src,
        dest,
        OverwriteChoice::Overwrite,
    );
    pairs.sort_by(|a, b| a.src.cmp(&b.src));

    let got: Vec<(String, String, String)> = pairs
        .iter()
        .map(|p| {
            (
                p.src.to_string_lossy().into_owned(),
                p.dest.to_string_lossy().into_owned(),
                p.name.clone(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "C:\\src\\dir\\a.txt".to_string(),
                "C:\\dest\\dir\\a.txt".to_string(),
                "a.txt".to_string()
            ),
            (
                "C:\\src\\dir\\b.txt".to_string(),
                "C:\\dest\\dir\\b.txt".to_string(),
                "b.txt".to_string()
            ),
            (
                "C:\\src\\solo.txt".to_string(),
                "C:\\dest\\solo.txt".to_string(),
                "solo.txt".to_string()
            ),
        ]
    );
    // The material for a retry is the top-level item at submission (the folder for the files under
    // it, the file itself for a standalone one).
    assert_eq!(pairs[0].top_src, PathBuf::from("C:\\src\\dir"));
    assert_eq!(pairs[2].top_src, PathBuf::from("C:\\src\\solo.txt"));
}

/// A file skipped because of a conflict is not pushed (only what was carried is pushed).
///
/// Fails under a mutation that pushes even after the skip — verification would compare a
/// destination that cannot exist (or the user's pre-existing one) with the source and report a
/// "mismatch".
#[test]
fn streaming_copy_does_not_collect_skipped_items() {
    let src = source_with_a_folder_and_a_file();
    // Only `solo.txt` is already in the destination = make it choose skip.
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\solo.txt"]));

    let pairs = collect_pairs(
        vec![
            PathBuf::from("C:\\src\\solo.txt"),
            PathBuf::from("C:\\src\\dir"),
        ],
        src,
        dest,
        OverwriteChoice::Skip,
    );

    assert!(
        pairs
            .iter()
            .all(|p| p.src.as_path() != std::path::Path::new("C:\\src\\solo.txt")),
        "the skipped solo.txt was pushed: {pairs:?}"
    );
    // The two items under the folder that did not conflict are carried and pushed (to tell this
    // apart from a mutation that empties the list).
    assert_eq!(pairs.len(), 2, "{pairs:?}");
}

/// When "keep both" lands under an alternative name, the pushed pair holds **that alternative
/// name** in `dest_name` (#1387).
///
/// If the retry came in under the original name (`solo.txt`), it would overwrite the existing file
/// that was kept. Fails under a mutation that always sets `dest_name` to `name`. The naming rule is
/// `unique_name::resolve_duplicate_name`.
#[test]
fn keep_both_records_the_landed_name() {
    let src = source_with_a_folder_and_a_file();
    let dest = Arc::new(MockFileSystem::new(vec!["C:\\dest", "C:\\dest\\solo.txt"]));

    let pairs = collect_pairs(
        vec![PathBuf::from("C:\\src\\solo.txt")],
        src,
        dest,
        OverwriteChoice::KeepBoth,
    );

    assert_eq!(pairs.len(), 1, "{pairs:?}");
    assert_eq!(pairs[0].name, "solo.txt");
    assert_eq!(pairs[0].dest_name, "solo~1.txt");
    assert_eq!(pairs[0].dest, PathBuf::from("C:\\dest\\solo~1.txt"));
}
