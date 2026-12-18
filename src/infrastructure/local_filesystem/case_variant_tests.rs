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

/// A failed item keeps its own owner, so its retry goes by the name planned for it (#3399). `A.txt`
/// is held open, and the items are named as a flatten copy names them.
///
/// Fails when: the row of `A.txt` belongs to `a.txt` (a deeper item among the items, or the folder
/// typed in another case), or its `src` is not spelled as submitted, so the retry does not know it
/// is the item itself.
#[test]
fn a_failed_case_twin_keeps_its_own_owner() {
    use std::os::windows::fs::OpenOptionsExt;
    let _com = ComScope::new();
    let temp = tempfile::TempDir::new().expect("temp dir");
    let Some((src, dest)) = sides(temp.path()) else {
        return;
    };
    std::fs::create_dir(src.join("deep")).expect("folder");
    std::fs::write(src.join("deep").join("x.txt"), "x").expect("file");

    for (folder, deep) in [(src.clone(), true), (temp.path().join("SRC"), false)] {
        let mut items = vec![
            (folder.join("A.txt"), "sub_A.txt"),
            (folder.join("a.txt"), "sub_a.txt"),
        ];
        if deep {
            items.push((folder.join("deep").join("x.txt"), "sub_deep_x.txt"));
        }
        let srcs: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
        let names: Vec<Option<String>> = items.iter().map(|(_, n)| Some(n.to_string())).collect();
        let hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(src.join("A.txt"))
            .expect("hold the file");
        let handling = transfer::ConflictHandling::unattended(
            crate::domain::job_ui::UnattendedPolicy::Overwrite,
        );
        let (outcome, result) = transfer::copy_items_partial(
            &srcs,
            Some(&names),
            &dest,
            None,
            None,
            None,
            handling,
            false,
        );
        drop(hold);
        // Named by its real name, also when the row is spelled as submitted.
        assert!(
            matches!(&result, Err(AppError::ItemsNotTransferred(names)) if names == "A.txt"),
            "{result:?}"
        );
        let rows: Vec<(PathBuf, PathBuf, String)> = outcome
            .unfinished
            .into_iter()
            .map(|u| (u.top_src, u.src, u.name))
            .collect();
        let held = folder.join("A.txt");
        assert_eq!(
            rows,
            [(held.clone(), held, "A.txt".to_string())],
            "{folder:?}"
        );
        let arrived = contents(&dest);
        assert!(arrived.contains(&("sub_a.txt".to_string(), "a.txt".to_string())));
        for (name, _) in &arrived {
            std::fs::remove_file(dest.join(name)).expect("clear the destination");
        }
    }
}

/// `Box` and a file inside its case twin `box` are submitted together, and `Box\f.txt` is skipped
/// because the destination has one (unattended "skip"). The separately submitted `box\f.txt` is
/// deeper and folds to the same key (review of PR#3427); in a move it is gone from the source by
/// the time the row is attributed (the second review).
///
/// Fails when: the row of `Box\f.txt` is given to `box\f.txt` — its retry would carry the other
/// file (or a missing one) and leave the skipped one behind.
#[test]
fn a_skipped_file_in_a_case_twin_folder_stays_with_its_folder() {
    let _com = ComScope::new();
    for moving in [false, true] {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let Some((src, dest)) = sides(temp.path()) else {
            return;
        };
        for dir in ["Box", "box"] {
            std::fs::create_dir(src.join(dir)).expect("folder");
            std::fs::write(src.join(dir).join("f.txt"), dir).expect("file");
        }
        std::fs::create_dir(dest.join("Box")).expect("folder at the destination");
        std::fs::write(dest.join("Box").join("f.txt"), "kept").expect("file at the destination");
        let srcs = [src.join("Box"), src.join("box").join("f.txt")];
        let handling =
            transfer::ConflictHandling::unattended(crate::domain::job_ui::UnattendedPolicy::Skip);
        let (outcome, result) = if moving {
            transfer::move_items_partial(&srcs, None, &dest, None, None, None, handling)
        } else {
            transfer::copy_items_partial(&srcs, None, &dest, None, None, None, handling, false)
        };
        result.expect("a skip is not a failure");
        assert_eq!(
            src.join("box").join("f.txt").exists(),
            !moving,
            "the other file was carried"
        );
        let skipped = src.join("Box").join("f.txt");
        let rows: Vec<(PathBuf, PathBuf, Vec<String>)> = outcome
            .unfinished
            .into_iter()
            .map(|u| (u.top_src, u.src, u.rel_dir))
            .collect();
        assert_eq!(
            rows,
            [(src.join("Box"), skipped, vec!["Box".to_string()])],
            "moving: {moving}"
        );
    }
}
