//! Rescue of abnormal names (a trailing period / space, a bare reserved device name) (#1706).
//!
//! # What is checked here is "the real route is connected"
//!
//! The gatekeeper for the judgment and the conversion itself lives in the pure unit tests of
//! [`crate::infrastructure::win32_path`] (they depend on neither the FS nor the environment).
//! These tests create abnormal names on a real disk and check that listing → lookup → rename /
//! deletion go through, and that **the neighboring item is not dragged in**.
//!
//! # Do not check only "it disappeared"
//!
//! The trouble with a trailing period is that the ordinary namespace resolves `CON.` to the
//! existing `CON` (measured). So an implementation whose rescue fails does not "return an
//! error"; it **deletes a different item**. A check must always pair "the targeted side
//! disappeared" with "the neighbor remains".

use super::*;
use crate::domain::file_system::{FileSystem, collect_directory};
use crate::infrastructure::win32_path;
use crate::tests::abnormal_names as fixture;
use crate::tests::recycle_bin::Recycled;
use tempfile::TempDir;

/// The listing and lookup entry points let abnormal names through.
///
/// Previously the reserved-name check of `validate_file_name` took effect here, leaving a state
/// where **an item visible in the listing could not be looked up** (#1706).
#[test]
fn listing_and_get_item_reach_abnormal_names() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let space = fixture::create_file(tmp.path(), "space ");
    let con = fixture::create_file(tmp.path(), "CON");
    let condir = fixture::create_dir(tmp.path(), "AUX");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, tmp.path()).expect("can be listed");
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    for expected in ["dot.", "space ", "CON", "AUX"] {
        assert!(
            names.contains(&expected),
            "{expected:?} is not in the listing: {names:?}"
        );
    }

    for path in [&dot, &space, &con, &condir] {
        let item = fs
            .get_item(path)
            .unwrap_or_else(|e| panic!("{path:?} can be looked up: {e}"));
        assert_eq!(item.path, *path);
    }
    assert_eq!(
        fs.get_item(&condir).expect("AUX").file_type,
        crate::domain::file_system::FileType::Directory
    );

    // `exists` also must not turn into the ordinary namespace (`Path::exists()` looks up `dot.`
    // as `dot`, so an implementation that lets it through could answer "exists" for an **item
    // that does not exist**).
    assert!(query::exists(&dot));
    assert!(query::exists(&space));
    assert!(!query::exists(&tmp.path().join("dot")));
}

/// **The contents of a folder named after a bare reserved device name can also be listed**
/// (#1706).
///
/// A reserved name does not fall under `relies_on_win32_normalization`, so the enumeration
/// pattern is made verbatim even by the default conversion. What was blocking it was only the
/// reserved-name check of `validate_file_name`, and it started to pass once the validation was
/// split — `path_handling.md` §4.8 says so, so this is **pinned by an actual listing, not by
/// prose**.
#[test]
fn listing_enters_a_directory_named_after_a_reserved_device() {
    let tmp = TempDir::new().expect("temp dir");
    let aux = fixture::create_dir(tmp.path(), "AUX");
    std::fs::write(aux.join("inside.txt"), b"x").expect("write");

    let fs = LocalFileSystem::new();
    let items = collect_directory(&fs, &aux).expect("a folder with a reserved name can be listed");
    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"inside.txt"), "{names:?}");
}

/// A folder with a trailing period / space can be entered, and what is below it can be descended
/// into too (#1719).
#[test]
fn listing_enters_a_directory_with_a_trailing_period_or_space() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        std::fs::write(win32_path::exact_path(&dir.join("inside.txt")), b"x").expect("write");
        // Also make one level below, where the ancestor is the abnormal name.
        let sub = dir.join("sub");
        std::fs::create_dir(win32_path::exact_path(&sub)).expect("create sub");
        std::fs::write(win32_path::exact_path(&sub.join("deep.txt")), b"x").expect("write deep");

        let names = listed_names(&fs, &dir);
        assert!(
            names.contains(&"inside.txt".to_string()),
            "{dir_name:?} can be listed: {names:?}"
        );
        let deep = listed_names(&fs, &sub);
        assert!(
            deep.contains(&"deep.txt".to_string()),
            "what is below {dir_name:?} can be descended into: {deep:?}"
        );
    }
}

/// **Do not show the contents of the neighboring folder** (the core of #1719).
///
/// With the default conversion, `C:\dir\dotdir.\*` is resolved to `C:\dir\dotdir\*` in the
/// ordinary namespace. If an ordinary `dotdir` is next to it, `FindFirstFileW` **succeeds and
/// returns the neighbor's contents** — no error appears, so to the app it only looks as if it
/// opened correctly (measured). So the check puts "its own children appear" and "the neighbor's
/// children do not appear" **as a pair**.
#[test]
fn listing_does_not_fall_through_to_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    for (abnormal, neighbour) in [("dotdir.", "dotdir"), ("spacedir ", "spacedir")] {
        let plain = tmp.path().join(neighbour);
        std::fs::create_dir(&plain).expect("create neighbour");
        std::fs::write(plain.join("NEIGHBOUR.txt"), b"x").expect("write neighbour child");

        let dir = fixture::create_dir(tmp.path(), abnormal);
        std::fs::write(win32_path::exact_path(&dir.join("MINE.txt")), b"x").expect("write own");

        let names = listed_names(&fs, &dir);
        assert!(
            names.contains(&"MINE.txt".to_string()),
            "the children of {abnormal:?} itself appear: {names:?}"
        );
        assert!(
            !names.contains(&"NEIGHBOUR.txt".to_string()),
            "children of the neighbor ({neighbour:?}) must not mix into {abnormal:?}: {names:?}"
        );

        // The neighbor's side must also be seen correctly on its own (do not read "fixed" by
        // looking at only one of them).
        let neighbour_names = listed_names(&fs, &plain);
        assert!(
            neighbour_names.contains(&"NEIGHBOUR.txt".to_string())
                && !neighbour_names.contains(&"MINE.txt".to_string()),
            "{neighbour:?} shows only its own children: {neighbour_names:?}"
        );
    }
}

/// The existence check of the displayed folder does not mix up an abnormal-name folder (#1719).
///
/// If this does not pass, even after the enumeration is fixed, **the 1-second periodic check
/// (#552 / #1198) sends the view to an ancestor**. Conversely, when a neighbor exists it answers
/// "alive because the neighbor exists", and a disappearance goes unnoticed.
#[test]
fn folder_existence_check_points_at_the_abnormal_directory_itself() {
    use crate::presentation::utils::path_presence;

    let tmp = TempDir::new().expect("temp dir");
    let dotdir = fixture::create_dir(tmp.path(), "dotdir.");
    let spacedir = fixture::create_dir(tmp.path(), "spacedir ");

    assert!(
        !path_presence(&dotdir).is_missing(),
        "an existing `dotdir.` must not be called \"gone\""
    );
    assert!(
        !path_presence(&spacedir).is_missing(),
        "an existing `spacedir ` must not be called \"gone\""
    );

    // Remove only the abnormal-name side while leaving the neighbor. If it is looked up in the
    // ordinary form, it looks at the neighbor and answers "alive".
    std::fs::create_dir(tmp.path().join("dotdir")).expect("create neighbour");
    std::fs::remove_dir(win32_path::exact_path(&dotdir)).expect("remove dotdir.");
    assert!(
        path_presence(&dotdir).is_missing(),
        "even with a neighboring `dotdir`, the gone `dotdir.` is Missing"
    );
}

/// The path of an abnormal name that does not exist becomes `PathNotFound`, not an "empty
/// folder" (#1719).
///
/// When the enumeration fails with "no match" and absence is checked with `Path::exists()`,
/// **the ordinary namespace finds the neighbor and answers "exists"**. That branch is treated as
/// "exists but empty", so the symptom is that **a nonexistent folder opens as an empty folder**.
#[test]
fn a_nonexistent_abnormal_path_is_reported_as_missing_not_empty() {
    let tmp = TempDir::new().expect("temp dir");
    // Create only the neighbor (`foo\bar`). No item named `foo.` exists.
    std::fs::create_dir_all(tmp.path().join("foo").join("bar")).expect("create_dir_all");

    let fs = LocalFileSystem::new();
    let err = collect_directory(&fs, &tmp.path().join("foo.").join("bar"))
        .expect_err("`foo.\\bar` cannot be opened");
    assert!(
        matches!(err, AppError::PathNotFound(_)),
        "it is PathNotFound: {err:?}"
    );

    // Control: an existing empty abnormal-name folder gives an empty listing (not an error).
    let empty = fixture::create_dir(tmp.path(), "empty.");
    assert!(
        listed_names(&fs, &empty).is_empty(),
        "an existing empty folder gives an empty listing"
    );
}

/// Watching starts even on an abnormal-name folder (#1719).
///
/// If it cannot be opened, the worker **keeps retrying the reopen forever**, so the symptom is
/// not an error but "updates of only that folder are not reflected". The point is not to place a
/// neighbor — if a neighbor exists, it can be opened even in the ordinary form (**watching the
/// neighbor**), and the fact that it started is itself no basis for telling them apart.
#[test]
fn directory_watch_arms_on_an_abnormal_directory() {
    use std::time::Duration;

    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();
    let watchable = <LocalFileSystem as FileSystem>::as_watchable(&fs).expect("watchable");

    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        let watch = watchable
            .watch(&dir, Box::new(|| {}), None, Duration::from_millis(150))
            .expect("can create a watch handle");
        assert!(
            watch.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "even {dir_name:?} reaches ReadDirectoryChangesW"
        );
    }
}

/// The capacity in the status bar appears even while an abnormal-name folder is open (#1719).
///
/// A failure does not become an exception and **the display just silently disappears**, so it is
/// hard to notice in the real display (the same type as the review finding of #1327).
#[test]
fn disk_capacity_is_available_inside_an_abnormal_directory() {
    let tmp = TempDir::new().expect("temp dir");
    for dir_name in ["dotdir.", "spacedir "] {
        let dir = fixture::create_dir(tmp.path(), dir_name);
        assert!(
            crate::presentation::utils::disk_free_total(&dir).is_some(),
            "the capacity can be queried even for {dir_name:?}"
        );
    }
}

/// Lines up the names in the listing (excluding `..`).
fn listed_names(fs: &LocalFileSystem, dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = collect_directory(fs, dir)
        .unwrap_or_else(|e| panic!("{dir:?} can be listed: {e}"))
        .iter()
        .map(|i| i.name.clone())
        .filter(|n| n != "..")
        .collect();
    names.sort();
    names
}

/// Abnormal names can be fixed by renaming. **The neighboring item is not dragged in.**
#[test]
fn rename_rescues_abnormal_names_without_touching_neighbours() {
    let tmp = TempDir::new().expect("temp dir");
    // `CON.` is resolved to `CON` in the ordinary namespace. Place both to detect a mix-up.
    fixture::create_file(tmp.path(), "CON");
    let con_dot = fixture::create_file(tmp.path(), "CON.");
    let dot = fixture::create_file(tmp.path(), "dot.");
    fixture::create_file(tmp.path(), "dot");

    let fs = LocalFileSystem::new();

    fs.rename(&con_dot, "con_fixed.txt", None)
        .expect("`CON.` can be renamed");
    assert!(!fixture::exists(&con_dot), "`CON.` is gone");
    assert!(
        fixture::exists(&tmp.path().join("con_fixed.txt")),
        "the rename destination exists"
    );
    assert!(
        fixture::exists(&tmp.path().join("CON")),
        "the neighboring `CON` was not dragged in"
    );

    fs.rename(&dot, "dot_fixed.txt", None)
        .expect("`dot.` can be renamed");
    assert!(!fixture::exists(&dot));
    assert!(fixture::exists(&tmp.path().join("dot_fixed.txt")));
    assert!(
        fixture::exists(&tmp.path().join("dot")),
        "the neighboring `dot` was not dragged in"
    );
}

/// A bare reserved device name can also be renamed.
#[test]
fn rename_rescues_bare_reserved_device_names() {
    let tmp = TempDir::new().expect("temp dir");
    let con = fixture::create_file(tmp.path(), "CON");
    let lpt = fixture::create_dir(tmp.path(), "LPT1");

    let fs = LocalFileSystem::new();
    fs.rename(&con, "con_fixed.txt", None).expect("CON");
    fs.rename(&lpt, "lpt_fixed", None).expect("LPT1");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["con_fixed.txt".to_string(), "lpt_fixed".to_string()]
    );
}

/// If the rename destination already exists, an error is returned **without overwriting**.
///
/// Adding `MOVEFILE_REPLACE_EXISTING` to `MoveFileExW` deletes the existing item without even
/// leaving it in the Recycle Bin. The shell route numbers automatically with
/// `FOF_RENAMEONCOLLISION`, so it never clobbers in the first place.
#[test]
fn rename_does_not_overwrite_an_existing_name() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let occupied = tmp.path().join("taken.txt");
    std::fs::write(&occupied, b"keep me").expect("write");

    let fs = LocalFileSystem::new();
    let err = fs
        .rename(&dot, "taken.txt", None)
        .expect_err("a collision becomes an error");
    assert!(
        matches!(err, AppError::AlreadyExists(_)),
        "it is AlreadyExists: {err:?}"
    );
    assert_eq!(
        std::fs::read(&occupied).expect("read"),
        b"keep me",
        "the existing contents remain"
    );
    assert!(fixture::exists(&dot), "the original item also remains");
}

/// The direction of **creating** an abnormal name is still refused (what #1706 loosened was only
/// the operation side).
#[test]
fn rename_still_refuses_to_create_an_abnormal_name() {
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(tmp.path(), "dot.");

    let fs = LocalFileSystem::new();
    for new_name in ["bad.", "bad ", "CON"] {
        assert!(
            matches!(
                fs.rename(&normal, new_name, None),
                Err(AppError::InvalidFileName(_))
            ),
            "renaming to {new_name:?} is refused"
        );
        // The validation of the new name is the same on the rescue route (the target is an
        // abnormal name).
        assert!(
            matches!(
                fs.rename(&dot, new_name, None),
                Err(AppError::InvalidFileName(_))
            ),
            "renaming to {new_name:?} is refused on the rescue route too"
        );
    }
    assert!(
        fixture::exists(&dot),
        "as a result of refusing, the item did not move"
    );
}

/// Sending to the Recycle Bin **does not turn into permanent deletion** (#1706).
///
/// If this were an implementation that deletes silently, the user would have an irreversible
/// deletion after answering "move to the Recycle Bin?". It returns an error, and we even check
/// that **nothing was deleted**.
#[test]
fn trashing_an_abnormal_name_fails_instead_of_deleting_permanently() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let con = fixture::create_file(tmp.path(), "CON");

    let fs = LocalFileSystem::new();
    // They are expected to be refused and not enter the Recycle Bin, but pass the guard to
    // **keep the entry point single** (#1786). If the implementation changed to "send without
    // refusing", this would become the side that creates remnants, so no exclusion is made.
    let (_trash, result) = Recycled::send(&fs, &[dot.clone(), con.clone()]);
    let err = result.expect_err("sending to the Recycle Bin is not possible");
    assert!(
        matches!(err, AppError::UntrashableName(_)),
        "it is UntrashableName: {err:?}"
    );
    assert!(fixture::exists(&dot), "it is not gone");
    assert!(fixture::exists(&con), "it is not gone");
}

/// Permanent deletion can remove them (files, a non-empty directory, a bare reserved name).
#[test]
fn permanent_delete_removes_abnormal_names() {
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let space = fixture::create_file(tmp.path(), "space ");
    let con = fixture::create_file(tmp.path(), "CON");
    let dotdir = fixture::create_dir(tmp.path(), "dotdir.");
    // A non-empty directory (it cannot be removed by a single `RemoveDirectoryW`)
    std::fs::write(
        crate::infrastructure::win32_path::exact_path(&dotdir.join("inner.txt")),
        b"x",
    )
    .expect("write inner");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(
        &[dot.clone(), space.clone(), con.clone(), dotdir.clone()],
        None,
        None,
        None,
        None,
    )
    .expect("can be permanently deleted");

    assert!(
        fixture::real_names(tmp.path()).is_empty(),
        "everything is gone"
    );
}

/// In a permanent deletion mixing ordinary names and abnormal names, both routes run.
///
/// An implementation split into a shell route and a non-shell route easily breaks in the form of
/// **running only one of them and returning success**.
#[test]
fn permanent_delete_handles_a_mixed_selection() {
    // The ordinary-name side goes through `IFileOperation` (COM). Initialize explicitly, as in
    // the other deletion tests — the production call site is the job's worker thread, where it
    // is already initialized.
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let keep = tmp.path().join("keep.txt");
    std::fs::write(&keep, b"x").expect("write");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(&[normal.clone(), dot.clone()], None, None, None, None)
        .expect("can be permanently deleted");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["keep.txt".to_string()]
    );
}

/// A deletion does not drag in **the neighboring item**.
///
/// If `CON.` is deleted in the ordinary form, the ordinary namespace resolves it to `CON` and
/// deletes **an item the user did not select**. Whether the name itself can be pointed at can
/// only be told apart by this pair.
#[test]
fn permanent_delete_does_not_hit_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    fixture::create_file(tmp.path(), "CON");
    let con_dot = fixture::create_file(tmp.path(), "CON.");
    fixture::create_file(tmp.path(), "dot");
    let dot = fixture::create_file(tmp.path(), "dot.");

    let fs = LocalFileSystem::new();
    fs.delete_items_permanently(&[con_dot.clone(), dot.clone()], None, None, None, None)
        .expect("can be permanently deleted");

    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["CON".to_string(), "dot".to_string()],
        "only the trailing-period side is gone"
    );
}

/// The cleanup of an empty folder (`remove_empty_dir`, #2029) does not drag in **the neighboring
/// item** (PR#2064 review P1).
///
/// If it is passed to `remove_dir` in the ordinary namespace, `dot.` is resolved to `dot`. If
/// the neighboring `dot` is empty, **the side the user did not select is deleted and `Ok` is
/// returned**, while `dot.` remains as it is. Check as a pair:
///
/// - `dot.` (empty) and `dot` (with a child) ... only `dot.` is gone, and the child of `dot`
///   remains.
/// - `dot.` (with a child) and `dot` (empty) ... `dot.` is not empty, so `Err`. **`dot` also
///   remains** — if it were deleted, the contract "fails unless empty" would have been satisfied
///   by the neighbor.
#[test]
fn remove_empty_dir_does_not_hit_the_normalized_neighbour() {
    let tmp = TempDir::new().expect("temp dir");
    let fs = LocalFileSystem::new();

    // An empty `dot.` and a `dot` with a child.
    let dot = fixture::create_dir(tmp.path(), "dot");
    fixture::create_file(&dot, "child.txt");
    let dot_dot = fixture::create_dir(tmp.path(), "dot.");
    fs.remove_empty_dir(&dot_dot)
        .expect("an empty `dot.` can be removed");
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string()],
        "only the trailing-period side is gone"
    );
    assert!(
        dot.join("child.txt").exists(),
        "the neighbor's child is gone"
    );

    // A `dot.` with a child and an empty `dot`.
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_dir(tmp.path(), "dot");
    let dot_dot = fixture::create_dir(tmp.path(), "dot.");
    fixture::create_file(&dot_dot, "child.txt");
    assert!(
        fs.remove_empty_dir(&dot_dot).is_err(),
        "a non-empty `dot.` must not be removable"
    );
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string(), "dot.".to_string()],
        "the neighboring `dot` was not dragged in and removed"
    );
    assert!(dot.exists());
}

// ---- copy / move / duplicate (#1720) ----
//
// A transfer removes the names the shell cannot point at **before passing them** and returns the
// misses by name. What is checked here is not only "it becomes an Err" but **that the
// neighboring item is not touched** (a request for `dot.` is resolved to the existing `dot`).
// Unlike a deletion, a transfer cannot be judged by "it disappeared", so the pair is "nothing
// was added to the destination" and "it remains at the move source".

/// Creates the source and the destination, and returns `(move source, destination)`.
fn transfer_dirs(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let src = tmp.path().join("src");
    let dest = tmp.path().join("dest");
    std::fs::create_dir_all(&src).expect("src dir");
    std::fs::create_dir_all(&dest).expect("dest dir");
    (src, dest)
}

/// Items that could not be transferred are **not silently skipped** (#1720).
///
/// The shell's transfer queues all items into a single `IFileOperation`, so if one ordinary name
/// could be queued, `PerformOperations()` succeeds. The old implementation returned that as
/// `Ok`, and **could not notice that the items were missing from the destination**. The
/// expectation is to transfer what could be queued and return the misses.
#[test]
fn copy_reports_the_items_it_could_not_transfer() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(&src_dir, "dot.");
    let con = fixture::create_file(&src_dir, "CON");

    let err = transfer::copy_items(
        &[normal.clone(), dot.clone(), con.clone()],
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect_err("the misses are reported");

    match &err {
        AppError::ItemsNotTransferred(names) => {
            assert!(
                names.contains("dot."),
                "the target name is included: {names}"
            );
            assert!(
                names.contains("CON"),
                "the target name is included: {names}"
            );
        }
        other => panic!("it is ItemsNotTransferred: {other:?}"),
    }
    assert_eq!(
        fixture::real_names(&dest),
        vec!["normal.txt".to_string()],
        "what could be queued is transferred (do not stop everything just to report)"
    );
    assert!(fixture::exists(&dot), "the source remains");
    assert!(fixture::exists(&con), "the source remains");
}

/// Even with misses, **the results of what could be transferred are returned** (#1720 / PR#1729
/// review P1).
///
/// A transfer queues all items into a single `IFileOperation`, so even if it ends with `Err`,
/// the other items have actually been transferred. If the results (`TransferDest`) are thrown
/// away, `CopyJob` / `MoveJob` cannot put anything into the history, and **the Undo right after
/// undoes an unrelated earlier operation**. Check also, as a pair, that missed captures (= items
/// that could not be passed) are not mixed into the results — mixing them would make a
/// nonexistent destination a target of Undo.
#[test]
fn a_failed_transfer_still_reports_what_it_transferred() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    let dot = fixture::create_file(&src_dir, "dot.");

    let (outcome, result) = transfer::copy_items_partial(
        &[normal.clone(), dot.clone()],
        None,
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
        false,
    );
    let dests = outcome.dests;
    // **Items that could not be passed are also listed** (#1904). `ItemsNotTransferred` is a
    // single string with the names folded together, so the items cannot be taken out of it.
    assert_eq!(
        outcome
            .unfinished
            .iter()
            .map(|u| u.src.clone())
            .collect::<Vec<_>>(),
        vec![dot.clone()],
        "the items that could not be passed to the shell are listed"
    );

    assert!(
        matches!(result, Err(AppError::ItemsNotTransferred(_))),
        "the misses are reported: {result:?}"
    );
    assert_eq!(
        dests.len(),
        1,
        "the results of what was transferred are returned: {dests:?}"
    );
    assert_eq!(
        dests[0].src, normal,
        "the results are those of the item that was transferred"
    );
    assert_eq!(dests[0].dest, dest.join("normal.txt"));
    assert!(
        !dests[0].overwrote,
        "not overwritten = results that can be undone"
    );
}

/// Even a transfer of **only** abnormal names returns an error whose reason is clear (#1720).
///
/// The old implementation called `PerformOperations()` without being able to queue even one
/// item, and showed the user only `E_UNEXPECTED` (0x8000FFFF = "Catastrophic failure").
#[test]
fn transferring_only_abnormal_names_reports_them_instead_of_a_fatal_error() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let dot = fixture::create_file(&src_dir, "dot.");
    let space = fixture::create_file(&src_dir, "space ");

    for result in [
        transfer::copy_items(
            &[dot.clone(), space.clone()],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
        ),
        transfer::move_items(
            &[dot.clone(), space.clone()],
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
        ),
    ] {
        assert!(
            matches!(result, Err(AppError::ItemsNotTransferred(_))),
            "it is ItemsNotTransferred: {result:?}"
        );
    }
    assert!(
        fixture::real_names(&dest).is_empty(),
        "nothing was created at the destination"
    );
}

/// A transfer does not drag in **the neighboring item** (#1720).
///
/// Passing `dot.` to the shell makes the ordinary namespace drop the tail and grab the existing
/// `dot`. Measured (before the fix): copy duplicated the neighbor into the destination, and
/// **move moved a neighbor the user had not selected**. Whether it becomes an error cannot tell
/// them apart (the old implementation returned `Ok`), so it is checked by "nothing was added to
/// the destination" and "the neighbor remains".
#[test]
fn transfer_does_not_touch_the_normalized_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, dest) = transfer_dirs(&tmp);
    let dot = fixture::create_file(&src_dir, "dot.");
    let neighbour = src_dir.join("dot");
    std::fs::write(&neighbour, b"neighbour").expect("write");

    assert!(
        transfer::copy_items(
            std::slice::from_ref(&dot),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED
        )
        .is_err(),
        "the copy is returned as a miss"
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "no duplicate of the neighbor was made at the destination: {:?}",
        fixture::real_names(&dest)
    );

    assert!(
        transfer::move_items(
            std::slice::from_ref(&dot),
            &dest,
            None,
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED
        )
        .is_err(),
        "the move is returned as a miss"
    );
    assert_eq!(
        fixture::real_names(&src_dir),
        vec!["dot".to_string(), "dot.".to_string()],
        "both the neighbor and the target remain at the move source"
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "nothing was created at the destination"
    );
}

/// It does not land in the neighbor even when the **destination** is an abnormal name (#1720).
///
/// What is passed to `SHCreateItemFromParsingName` is not only src, so a transfer to `dotdir.`
/// is in a form where it could land in the neighboring `dotdir`. **By measurement it does not
/// happen** — the destination's leaf is refused by `validate_new_file_name` for a trailing
/// period / space, so it stops before reaching the shell (`InvalidFileName`).
///
/// This test is placed anyway because what blocks it is **not the transfer's judgment but "the
/// validation on the side that creates names"**. If that validation is removed, a transfer to
/// `dotdir.` **lands in the neighboring `dotdir\normal.txt` and returns `Ok`** (measured by
/// mutation; the test is not vacuous). **Which error it stops with is not asked**; only the
/// observable result "it does not land in the neighbor" is pinned.
///
/// A destination whose **ancestor**, not the leaf, is an abnormal name gets through this
/// validation, so that one is handled by the transfer side's gatekeeper
/// ([`transfer_into_a_destination_under_an_abnormal_ancestor_does_not_land_in_the_neighbour`]).
/// The inputs of the 2 gatekeepers do not overlap = removing either one always turns one of the
/// tests red.
#[test]
fn transfer_into_an_abnormal_destination_does_not_land_in_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");
    // The destination is a folder with a trailing period. Place an ordinary folder of the same
    // name next to it to detect a mix-up.
    let abnormal_dest = fixture::create_dir(tmp.path(), "dotdir.");
    let neighbour_dest = tmp.path().join("dotdir");
    std::fs::create_dir(&neighbour_dest).expect("neighbour dir");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &abnormal_dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );
    assert!(
        result.is_err(),
        "not reaching the destination is returned as an error: {result:?}"
    );
    assert!(
        fixture::real_names(&neighbour_dest).is_empty(),
        "nothing went into the neighboring folder: {:?}",
        fixture::real_names(&neighbour_dest)
    );
    assert!(
        fixture::real_names(&abnormal_dest).is_empty(),
        "nothing went into the targeted destination either (no rescue is done)"
    );
    assert!(fixture::exists(&normal), "the source remains");
}

/// It does not land in the neighboring folder even for a **destination where only an ancestor
/// is an abnormal name** (#1720).
///
/// The destination's leaf is stopped by `validate_new_file_name`, but if **the leaf is an
/// ordinary name** such as `dotdir.\sub`, that check passes. What follows is the shell's
/// resolution, so if a `dotdir` exists next to it, the transfer **lands in `dotdir\sub` and
/// returns `Ok`** (measured; `TransferDest` also points at the neighbor's path, so even Undo
/// faces the neighbor). Since #1719 made it possible to enter a folder with a trailing period,
/// this destination can be reached from the UI.
#[test]
fn transfer_into_a_destination_under_an_abnormal_ancestor_does_not_land_in_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    // The targeted destination: `dotdir.\sub` (the leaf is an ordinary name). Place a
    // `dotdir\sub` of the same structure next to it.
    let abnormal_parent = fixture::create_dir(tmp.path(), "dotdir.");
    let dest = abnormal_parent.join("sub");
    std::fs::create_dir(crate::infrastructure::win32_path::exact_path(&dest)).expect("sub");
    let neighbour_sub = tmp.path().join("dotdir").join("sub");
    std::fs::create_dir_all(&neighbour_sub).expect("neighbour");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );

    // What is named is **the destination's folder name**. If the source's name were given, a
    // user who saw an unremarkable file name would repeat the same operation.
    match &result {
        Err(AppError::UnaddressableDestination(name)) => assert_eq!(
            name, "dotdir.",
            "the folder name that is the cause is named"
        ),
        other => panic!("it is UnaddressableDestination: {other:?}"),
    }
    assert!(
        fixture::real_names(&neighbour_sub).is_empty(),
        "it did not land in the neighboring folder: {:?}",
        fixture::real_names(&neighbour_sub)
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "nothing went into the targeted destination either (no rescue is done)"
    );
}

/// For a destination whose ancestor is an abnormal name, **the neighboring folder is not even
/// created** (#1720 / PR#1729 review P2).
///
/// A test that creates the neighbor first cannot detect this hole. Both `dest.exists()` and
/// `create_dir_all` resolve in the ordinary form, so **when the neighbor does not exist yet**
/// they judge "the destination does not exist" and create the neighbor's `dotdir\sub` — although
/// nothing is transferred, the operation that ended in an error leaves an unintended folder in
/// the user's folder tree.
#[test]
fn transfer_into_a_destination_under_an_abnormal_ancestor_does_not_create_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let (src_dir, _) = transfer_dirs(&tmp);
    let normal = src_dir.join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    let abnormal_parent = fixture::create_dir(tmp.path(), "dotdir.");
    let dest = abnormal_parent.join("sub");
    std::fs::create_dir(win32_path::exact_path(&dest)).expect("sub");
    // Do **not** create the neighbor (`dotdir`). This is the distinguishing point of P2.
    let neighbour = tmp.path().join("dotdir");

    let result = transfer::copy_items(
        std::slice::from_ref(&normal),
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    );

    assert!(
        matches!(result, Err(AppError::UnaddressableDestination(_))),
        "that nothing was transferred is returned: {result:?}"
    );
    assert!(
        !neighbour.exists(),
        "the neighboring folder was not newly created: {:?}",
        fixture::real_names(tmp.path())
    );
    assert!(
        fixture::real_names(&dest).is_empty(),
        "nothing went into the targeted destination either"
    );
}

/// A duplicate also does not grab the neighbor (#1720).
///
/// Before the fix it returned `Ok(())`, and the **contents of the created file were the
/// neighbor's** (measured). Unlike a transfer it does not even become an error, so the judgment
/// looks as far as the contents.
#[test]
fn duplicate_refuses_an_abnormal_name_instead_of_copying_the_neighbour() {
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    std::fs::write(tmp.path().join("dot"), b"neighbour").expect("write neighbour");

    let err = transfer::duplicate_item(&dot, "dup.txt", None, None)
        .1
        .expect_err("cannot be duplicated");
    assert!(
        matches!(err, AppError::ItemsNotTransferred(_)),
        "it is ItemsNotTransferred: {err:?}"
    );
    assert_eq!(
        fixture::real_names(tmp.path()),
        vec!["dot".to_string(), "dot.".to_string()],
        "no duplicate of the neighbor was made"
    );
}

/// The declaration the UI uses to exclude items from being sent to the Recycle Bin (#1706).
#[test]
fn can_move_to_trash_reports_the_abnormal_ones() {
    let fs = LocalFileSystem::new();
    let w = <LocalFileSystem as FileSystem>::as_writable(&fs).expect("writable");
    for name in ["dot.", "space ", "CON", "com1"] {
        assert!(
            !w.can_move_to_trash(&PathBuf::from(format!(r"C:\dir\{name}"))),
            "{name:?} cannot be sent to the Recycle Bin"
        );
    }
    for name in ["normal.txt", "CON.txt", "CONTACT"] {
        assert!(
            w.can_move_to_trash(&PathBuf::from(format!(r"C:\dir\{name}"))),
            "{name:?} can be sent to the Recycle Bin"
        );
    }
}

/// Pins, together with the measurement, that **the shell API cannot address abnormal names**
/// (#1706).
///
/// This fact is the design of this feature itself — if they could be addressed, they could just
/// be put on `IFileOperation`, and neither the Recycle Bin, Undo nor shell notification would
/// be lost. All 3 entry points (parsing name / PIDL / name relative to the parent) are kept in
/// the measured form because the design should be reviewed if even one of them starts to work.
/// An equivalent boundary pin of the same shape is
/// `long_path_tests::shell_api_rejects_verbatim_paths_at_any_length`.
#[test]
fn shell_api_cannot_address_abnormal_names() {
    use crate::infrastructure::com_scope::ComScope;
    use crate::infrastructure::process_launch::to_wide;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    use windows::core::PCWSTR;

    let _com = ComScope::new();
    let tmp = TempDir::new().expect("temp dir");
    let normal = tmp.path().join("normal.txt");
    std::fs::write(&normal, b"x").expect("write");

    let parse = |path: &std::path::Path| -> Result<(), windows::core::HRESULT> {
        let wide = to_wide(path.as_os_str());
        unsafe {
            SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, IShellItem>(
                PCWSTR(wide.as_ptr()),
                None,
            )
        }
        .map(|_| ())
        .map_err(|e| e.code())
    };

    // Control: an ordinary name can be resolved (shows it is not a problem of the environment or
    // of how the test is built).
    assert!(parse(&normal).is_ok(), "an ordinary name can be resolved");

    for name in ["dot.", "space ", "CON", "AUX"] {
        let path = fixture::create_file(tmp.path(), name);
        assert!(
            parse(&path).is_err(),
            "{name:?} cannot be resolved by the shell (if it can, review the design)"
        );
    }
}

/// Reads the attributes **in a form that points at the name itself** (the measuring side;
/// #1727).
///
/// If measured through the same entry point as the side under test (`get_item`), it cannot be
/// noticed when both face the neighbor at the same time. Read it via the same `exact_path` as the
/// material making.
fn attributes_of(path: &std::path::Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(win32_path::exact_path(path))
        .unwrap_or_else(|e| panic!("cannot read the attributes of {path:?}: {e}"))
        .file_attributes()
}

/// Reads the modification time **in a form that points at the name itself** (the measuring side;
/// #1727).
fn modified_of(path: &std::path::Path) -> std::time::SystemTime {
    std::fs::symlink_metadata(win32_path::exact_path(path))
        .and_then(|m| m.modified())
        .unwrap_or_else(|e| panic!("cannot read the modification time of {path:?}: {e}"))
}

/// Writes the modification time **in a form that points at the name itself** (the material
/// making; #1727).
///
/// If the material is made with the side under test (`update_timestamps`), things add up when
/// that implementation keeps facing the neighbor and the read side also faces the neighbor.
fn set_modified(path: &std::path::Path, time: std::time::SystemTime) {
    let file = std::fs::File::options()
        .write(true)
        .open(win32_path::exact_path(path))
        .unwrap_or_else(|e| panic!("cannot open {path:?}: {e}"));
    file.set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap_or_else(|e| panic!("cannot write the modification time of {path:?}: {e}"));
}

/// One row of file verification points at **the same real item** (#1727 / #1728; PR#1738 review
/// finding P2).
///
/// `FileHashJob::hash_one` takes the hash from `FileSystem::open_read` and the signature and the
/// identity mark from `SignatureVerifier`, and lines them up as one row. If only `open_read` is
/// left in the ordinary namespace, the row for `dot.` becomes a row that corresponds to no file
/// at all: **the hash of the neighboring `dot` and the signature of this item**. Moreover
/// `identity` matches before and after on the abnormal-name side, so the existing guard that
/// watches for a swap during verification also passes through.
///
/// For the material, the **signed one is placed on the abnormal-name side** (a copy of
/// `kernel32.dll`). If the neighbor is left unsigned, both "the contents read are the same as
/// the signed binary" and "the signature could be read" become evidence that they pointed at the
/// same real item.
#[test]
fn hash_and_signature_come_from_the_same_file_for_abnormal_names() {
    use crate::application::file_signature::SignatureVerifier;
    use crate::infrastructure::authenticode::AuthenticodeVerifier;
    use std::io::Read;

    let source = std::path::Path::new(r"C:\Windows\System32\kernel32.dll");
    if !source.exists() {
        eprintln!("an environment without signed material (passes unverified)");
        return;
    }
    let tmp = TempDir::new().expect("temp dir");
    let neighbour = tmp.path().join("sig");
    std::fs::write(&neighbour, b"not a signed binary").expect("can create the neighbor");
    let odd = fixture::create_file(tmp.path(), "sig.");
    std::fs::copy(source, win32_path::exact_path(&odd)).expect("can copy to the abnormal name");

    let fs = LocalFileSystem::new();
    let mut hashed = Vec::new();
    fs.open_read(&odd)
        .expect("the abnormal name can be read")
        .read_to_end(&mut hashed)
        .expect("can be read to the end");
    let expected = std::fs::read(win32_path::exact_path(&odd)).expect("the real item can be read");
    assert_eq!(
        hashed.len(),
        expected.len(),
        "the source of the hash is the neighboring file (the neighbor is {} bytes)",
        std::fs::metadata(&neighbour).map(|m| m.len()).unwrap_or(0)
    );
    assert_eq!(hashed, expected, "the contents read match the real item");

    // The signature side on the same row must also be the same real item.
    let report = AuthenticodeVerifier
        .verify(&odd)
        .expect("the signature can be verified");
    assert!(
        report.trust.has_signature(),
        "the signature side is looking at the neighbor (unsigned): {:?}",
        report.trust
    );
    assert_ne!(
        AuthenticodeVerifier.identity(&odd),
        AuthenticodeVerifier.identity(&neighbour),
        "the identity mark must not point at the same real item as the neighbor"
    );
}

/// The write side (`open_write`) also does not grab the neighbor (#1727 / #1728).
///
/// When the destination is `dot.`, leaving it in the ordinary form **truncates and writes the
/// neighboring `dot`**. A transfer does not become an error, so the symptom is not "I copied it
/// but the contents differ" but "an unrelated file is destroyed".
#[test]
fn open_write_does_not_truncate_the_normalized_neighbour() {
    use std::io::Write;

    let tmp = TempDir::new().expect("temp dir");
    let neighbour = tmp.path().join("dot");
    std::fs::write(&neighbour, b"neighbour payload").expect("can create the neighbor");
    let odd = tmp.path().join("dot."); // Not created yet (looking at the new-creation route)

    let fs = LocalFileSystem::new();
    fs.open_write(&odd, None, None, None)
        .expect("the abnormal-name destination can be opened")
        .write_all(b"mine")
        .expect("can write");

    assert_eq!(
        std::fs::read(&neighbour).expect("the neighbor can be read"),
        b"neighbour payload",
        "the neighbor's contents must not be rewritten"
    );
    assert_eq!(
        std::fs::read(win32_path::exact_path(&odd)).expect("the abnormal name can be read"),
        b"mine",
        "it is written to the targeted side"
    );
}

/// Expresses `target` as a **path relative to the cwd** (starting with `..`). `None` if it is on
/// another drive.
///
/// The cwd is not rewritten (it is process-wide state, so it would drag in other tests running
/// in parallel). With the material left in `%TEMP%`, **a relative path pointing at it is
/// built**, making the same input as the state where the listing returns a relative path
/// (`list_directory(Path::new(".."))`).
fn relative_from_cwd(target: &Path) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let mut c = cwd.components().peekable();
    let mut t = target.components().peekable();
    // If the prefix (the drive) differs, it cannot be expressed relatively.
    if c.peek() != t.peek() {
        return None;
    }
    while c.peek().is_some() && c.peek() == t.peek() {
        c.next();
        t.next();
    }
    let mut rel = PathBuf::new();
    for _ in c {
        rel.push("..");
    }
    for comp in t {
        rel.push(comp);
    }
    Some(rel)
}

/// Attribute changes and timestamp reads/writes keep the real item of the **relative path** the
/// listing returns (#1727 / PR#1738 review finding P2).
///
/// `list_directory` puts a relative path with no prefix (`..\name`) into `FileItem.path` as it
/// is (`.` / `..` are not normalized because they mean "relative to the cwd"). If a path of this
/// form is passed through `normalize_path_buf`, **the leading `..` silently disappears** and
/// `..\name` turns into `name` directly under the cwd — meaning to change the parent's item, it
/// touches a completely different place.
///
/// The abnormal-name side is also checked as a pair. If left relative, `exact_wide` cannot make
/// it verbatim (a relative path has no origin) and it keeps grabbing the neighboring `dot`. Only
/// by anchoring to the cwd before normalizing does the rescue work even for relative paths.
#[test]
fn item_changes_keep_relative_paths_pointing_at_the_same_item() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let tmp = TempDir::new().expect("temp dir");
    let plain = tmp.path().join("plain.txt");
    std::fs::write(&plain, b"x").expect("write");
    let neighbour = tmp.path().join("dot");
    std::fs::write(&neighbour, b"x").expect("write");
    let odd = fixture::create_file(tmp.path(), "dot.");

    let (Some(rel_plain), Some(rel_odd)) = (relative_from_cwd(&plain), relative_from_cwd(&odd))
    else {
        eprintln!("cwd and %TEMP% are on different drives; this test does not hold (unverified)");
        return;
    };
    assert!(
        rel_plain.starts_with(".."),
        "it is a relative path starting with `..`: {rel_plain:?}"
    );

    let fs = LocalFileSystem::new();

    // Ordinary name: the real item of the relative path is kept (if `..` disappears, it becomes
    // a nonexistent path and fails).
    fs.set_attributes(&rel_plain, FILE_ATTRIBUTE_HIDDEN.0)
        .unwrap_or_else(|e| panic!("attributes can be changed by a relative path: {e}"));
    assert!(
        attributes_of(&plain) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
        "the item pointed at by the relative path becomes hidden"
    );

    // Abnormal name: the neighbor is not dragged in even by a relative path.
    let neighbour_before = attributes_of(&neighbour);
    fs.set_attributes(&rel_odd, FILE_ATTRIBUTE_HIDDEN.0)
        .unwrap_or_else(|e| panic!("can change abnormal-name attributes by relative path: {e}"));
    assert_eq!(
        attributes_of(&neighbour),
        neighbour_before,
        "the attributes of the neighboring `dot` must not change"
    );
    assert!(
        attributes_of(&odd) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
        "the targeted `dot.` becomes hidden"
    );

    // Timestamps go through the same entry point (both reading and writing).
    let wanted = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_400_000_000);
    let neighbour_mtime = modified_of(&neighbour);
    fs.update_timestamps(&rel_odd, None, Some(wanted), None, None)
        .unwrap_or_else(|e| panic!("timestamps can be changed by a relative path: {e}"));
    assert_eq!(
        modified_of(&neighbour),
        neighbour_mtime,
        "the modification time of the neighboring `dot` must not change"
    );
    assert_eq!(
        modified_of(&odd),
        wanted,
        "the timestamp of the targeted `dot.` changes"
    );
    assert_eq!(
        fs.read_timestamps(&rel_odd)
            .expect("timestamps can be read by a relative path")
            .modified,
        Some(wanted),
        "the read side also keeps the real item of the relative path"
    );
}

/// An attribute change does not rewrite **the neighboring item** (#1727).
///
/// With the default conversion, `SetFileAttributesW(r"…\dot.")` is resolved to `dot` in the
/// ordinary namespace and **returns `Ok(())` while making the neighbor hidden** (measured:
/// before `dot=0x20 dot.=0x20` → after `dot=0x2 dot.=0x20`). It is the same type as deletion and
/// rename (#1706), but since nothing disappears it goes unnoticed. So the check puts "the
/// targeted side changed" and "the neighbor did not change" **as a pair**.
#[test]
fn set_attributes_changes_the_abnormal_item_not_the_neighbour() {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);
        let neighbour_before = attributes_of(&plain);

        fs.set_attributes(&odd, FILE_ATTRIBUTE_HIDDEN.0)
            .unwrap_or_else(|e| panic!("attributes of {abnormal:?} can be changed: {e}"));

        assert_eq!(
            attributes_of(&plain),
            neighbour_before,
            "the attributes of the neighboring {neighbour:?} must not change"
        );
        assert!(
            attributes_of(&odd) & FILE_ATTRIBUTE_HIDDEN.0 != 0,
            "the targeted {abnormal:?} becomes hidden (the actual attributes are {:#x})",
            attributes_of(&odd)
        );
    }
}

/// A timestamp change does not rewrite **the neighboring item** (#1727).
///
/// The same shape as attributes: `CreateFileW` opens the neighbor and `SetFileTime` takes effect
/// on the neighbor. Timestamps only show up in the listing's columns, so there are even fewer
/// clues to notice that they changed.
#[test]
fn update_timestamps_writes_the_abnormal_item_not_the_neighbour() {
    use std::time::{Duration, SystemTime};

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);
        let neighbour_before = modified_of(&plain);
        let wanted = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);

        fs.update_timestamps(&odd, None, Some(wanted), None, None)
            .unwrap_or_else(|e| panic!("timestamps of {abnormal:?} can be changed: {e}"));

        assert_eq!(
            modified_of(&plain),
            neighbour_before,
            "the modification time of the neighboring {neighbour:?} must not change"
        );
        assert_eq!(
            modified_of(&odd),
            wanted,
            "the modification time of the targeted {abnormal:?} changes"
        );
    }
}

/// **Reading** timestamps also does not look at the neighbor (#1727).
///
/// `read_timestamps` is the source of the dialog's initial value and of **Undo's old value**
/// (`FilePropertiesController::capture_old_timestamps`). If this reads the neighbor, then after
/// the write side is fixed, **the neighbor's old timestamp is written back to the targeted
/// item** — before the fix both reading and writing faced the neighbor, so at least the round
/// trip added up. This is a combination that breaks if only one side is fixed, so it is placed
/// as a pair with the write side.
#[test]
fn read_timestamps_reads_the_abnormal_item_not_the_neighbour() {
    use std::time::{Duration, SystemTime};

    let fs = LocalFileSystem::new();
    for (abnormal, neighbour) in [("dot.", "dot"), ("space ", "space")] {
        let tmp = TempDir::new().expect("temp dir");
        let plain = tmp.path().join(neighbour);
        std::fs::write(&plain, b"x").expect("create neighbour");
        let odd = fixture::create_file(tmp.path(), abnormal);

        let neighbour_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let odd_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_200_000_000);
        set_modified(&plain, neighbour_time);
        set_modified(&odd, odd_time);

        let got = fs
            .read_timestamps(&odd)
            .unwrap_or_else(|e| panic!("timestamps of {abnormal:?} can be read: {e}"));
        assert_eq!(
            got.modified,
            Some(odd_time),
            "returns the target {abnormal:?} mtime (neighbor {neighbour:?}: {neighbour_time:?})"
        );
    }
}

/// Even when the permanent deletion of an abnormal name (a trailing period) is locked, the
/// holder can be named through Restart Manager (#1348 self-review M3). The own Win32 route
/// (`delete_without_shell`) does not go through the shell's `IFileOperationProgressSink`, so
/// this confirms that `crud::in_use_error` runs independently.
#[test]
fn permanently_deleting_a_locked_trailing_dot_file_names_the_holder() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(win32_path::exact_path(&dot))
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let err = fs
        .delete_items_permanently(std::slice::from_ref(&dot), None, None, None, None)
        .expect_err("permanent deletion of a locked abnormal name should fail");

    let AppError::FileInUse { name, apps } = &err else {
        panic!("it should fail naming the item as in use: {err:?}");
    };
    assert_eq!(name, "dot.");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "the own process should be named as the holder: apps={apps}"
    );
    assert!(fixture::exists(&dot), "the locked item remains");
}

/// Even when the rename of an abnormal name (a trailing period) is locked, the holder can be
/// named through Restart Manager (#1348 self-review M3). A check for the own Win32 route
/// (`rename_without_shell`).
#[test]
fn renaming_a_locked_trailing_dot_file_names_the_holder() {
    use crate::domain::error::AppError;
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().expect("temp dir");
    let dot = fixture::create_file(tmp.path(), "dot.");
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(win32_path::exact_path(&dot))
        .expect("Failed to lock file");

    let fs = LocalFileSystem::new();
    let err = fs
        .rename(&dot, "dot_fixed.txt", None)
        .expect_err("renaming a locked abnormal name should fail");

    let AppError::FileInUse { name, apps } = &err else {
        panic!("it should fail naming the item as in use: {err:?}");
    };
    assert_eq!(name, "dot.");
    assert!(
        apps.contains(&format!("PID {}", std::process::id())),
        "the own process should be named as the holder: apps={apps}"
    );
    assert!(fixture::exists(&dot), "the locked item remains");
}
