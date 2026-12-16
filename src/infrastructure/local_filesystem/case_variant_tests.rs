//! One operation on two items whose names differ only in case (#3387).
//!
//! They coexist in a case-sensitive NTFS folder. What an operation reports is the material of Undo
//! and Redo, so each test feeds the results of one step into the next, as the history does.

use super::*;
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::query::set_case_sensitive;
use crate::tests::recycle_bin::{self, Recycled};
use std::path::{Path, PathBuf};

/// The names double as the contents, so a swapped file shows up.
const NAMES: [&str; 2] = ["a.txt", "A.txt"];

/// The case-sensitive folders `src` (holding [`NAMES`]) and `dest` (empty) under `root`. `None`
/// where the attribute cannot be set.
fn sides(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let (src, dest) = (root.join("src"), root.join("dest"));
    for dir in [&src, &dest] {
        std::fs::create_dir(dir).expect("folder");
        if !set_case_sensitive(dir, true) {
            eprintln!("skipped: cannot set the case-sensitive attribute here");
            return None;
        }
    }
    for name in NAMES {
        std::fs::write(src.join(name), name).expect("file");
    }
    Some((src, dest))
}

/// `(name, contents)` of the files in `dir`, sorted.
fn contents(dir: &Path) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = std::fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| {
            let path = e.expect("entry").path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&path).expect("contents"))
        })
        .collect();
    found.sort();
    found
}

fn expected(pairs: [(&str, &str); 2]) -> Vec<(String, String)> {
    let mut pairs = pairs.map(|(n, c)| (n.to_string(), c.to_string())).to_vec();
    pairs.sort();
    pairs
}

fn both() -> Vec<(String, String)> {
    expected(NAMES.map(|n| (n, n)))
}

fn in_dir(dir: &Path) -> Vec<PathBuf> {
    NAMES.iter().map(|n| dir.join(n)).collect()
}

fn move_to(srcs: &[PathBuf], dest: &Path) -> Vec<PathBuf> {
    let handling = transfer::ConflictHandling::PREAPPROVED;
    let moved = transfer::move_items(srcs, dest, None, None, None, handling).expect("move");
    let landed: Vec<PathBuf> = moved.into_iter().map(|d| d.dest).collect();
    // Checked before the next step uses them: submitting one path twice makes the shell show a
    // dialog, and the test would hang instead of failing.
    assert_eq!(landed, in_dir(dest));
    landed
}

/// Fails when: both items are recorded with one destination, so the way back moves only one.
#[test]
fn a_move_of_both_goes_back_and_forth() {
    let _com = ComScope::new();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let Some((src, dest)) = sides(temp.path()) else {
        return;
    };

    let moved = move_to(&in_dir(&src), &dest);
    assert_eq!(contents(&dest), both());
    let back = move_to(&moved, &src);
    assert_eq!(contents(&src), both());
    assert!(contents(&dest).is_empty());
    move_to(&back, &dest);
    assert_eq!(contents(&dest), both());
}

/// The source folder is submitted in another case than it is stored, as when it was typed.
///
/// Fails when: the folded key is the only fallback of an exact match.
#[test]
fn a_move_of_both_goes_back_when_the_folder_was_typed_in_another_case() {
    let _com = ComScope::new();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let Some((src, dest)) = sides(temp.path()) else {
        return;
    };

    let moved = move_to(&in_dir(&temp.path().join("SRC")), &dest);
    move_to(&moved, &src);
    assert_eq!(contents(&src), both());
}

/// Fails when: both copies are recorded with one path, so the Undo deletes only one.
#[test]
fn the_copies_of_both_are_recorded_separately() {
    let _com = ComScope::new();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let Some((src, dest)) = sides(temp.path()) else {
        return;
    };
    let copy = || {
        let (outcome, result) = transfer::copy_items_partial(
            &in_dir(&src),
            None,
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
            false,
        );
        result.expect("copy");
        assert_eq!(contents(&dest), both());
        assert!(outcome.dests.iter().all(|d| !d.overwrote));
        let copies: Vec<PathBuf> = outcome.dests.into_iter().map(|d| d.dest).collect();
        assert_eq!(copies, in_dir(&dest));
        crud::delete_items_permanently(&copies, None, None, None).expect("delete the copies");
        assert!(contents(&dest).is_empty(), "a copy is left");
    };

    copy();
    copy();
    assert_eq!(contents(&src), both());
}

/// Fails when: both items are recorded with one path in the Recycle Bin, so the Undo restores one.
#[test]
fn each_deleted_item_has_its_own_path_in_the_recycle_bin() {
    let _com = ComScope::new();
    let temp = recycle_bin::temp_dir();
    let Some((src, _)) = sides(temp.path()) else {
        return;
    };

    let (bin, outcome, result) = Recycled::send_partial(&LocalFileSystem::new(), &in_dir(&src));
    result.expect("delete");

    assert!(contents(&src).is_empty());
    assert_eq!(outcome.deleted, in_dir(&src));
    let held: Vec<(String, String)> = outcome
        .trashed
        .iter()
        .map(|t| {
            let name = t.src.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&t.trash).expect("contents"))
        })
        .collect();
    assert_eq!(held, NAMES.map(|n| (n.to_string(), n.to_string())));
    drop(bin);
}

/// Fails when: both items are recorded with one new name, so the Undo renames only one.
#[test]
fn a_batch_rename_of_both_goes_back_and_forth() {
    let _com = ComScope::new();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let Some((src, _)) = sides(temp.path()) else {
        return;
    };
    let rename = |from: &[PathBuf], to: [&str; 2], intent| -> Vec<PathBuf> {
        let items: Vec<(PathBuf, String)> =
            from.iter().cloned().zip(to.map(str::to_string)).collect();
        let outcome = crud::rename_batch(&items, intent, None, None, None);
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.renamed, [0, 1]);
        let actual = |i| outcome.actual_paths.get(&i).cloned();
        let landed = [0, 1].map(|i| actual(i).expect("actual path")).to_vec();
        // Before the next step, as in `move_to`.
        assert_eq!(landed, to.map(|n| src.join(n)));
        landed
    };
    use crate::domain::file_system::RenameIntent::{NewName, RestoreName};

    // The new names differ only in case too.
    let renamed = rename(&in_dir(&src), ["x.txt", "X.txt"], NewName);
    let after = expected([("x.txt", "a.txt"), ("X.txt", "A.txt")]);
    assert_eq!(contents(&src), after);
    let back = rename(&renamed, NAMES, RestoreName);
    assert_eq!(contents(&src), both());
    rename(&back, ["x.txt", "X.txt"], NewName);
    assert_eq!(contents(&src), after);
}
