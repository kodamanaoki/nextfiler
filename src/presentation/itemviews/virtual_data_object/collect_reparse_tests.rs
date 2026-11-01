//! Collecting virtual entries does not follow a reparse point (#1535).
//!
//! The point is to make the source the **real `LocalFileSystem`**. The local FS returns a directory
//! junction not as `FileType::Symlink` but as `FileType::Directory` +
//! `FILE_ATTRIBUTE_REPARSE_POINT`, so `resolve_kind` judges it a "folder" and descends into it.
//! Merely setting the attribute bit in a mock does not confirm that "it is really enumerated that
//! way" (the same reason as `cross_fs_reparse_tests` / `reparse_point_tests`).
//!
//! The local FS reaches this entry point only when it gets past `is_same_filesystem` (instance
//! identity), but `SearchFileSystem` delegates the enumeration of search result items straight to
//! the base FS, so a drag from local search results takes exactly this form. The SFTP / FTP side
//! (`FileType::Symlink` + `attributes = 0`) has no attribute bit, so the mock test of `collect`
//! (`symlink_child_is_not_descended`) covers it.

use super::collect::{Collected, SourceItem, collect_entries};
use crate::domain::error::AppError;
use crate::domain::{FileSystem, FileType};
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::links::{make_junction, try_file_symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

/// Runs `collect_entries` with the real local FS as the source.
///
/// **Wrap it in a separate thread + `recv_timeout`.** Without a guard it would descend a junction
/// cycle without limit, and the only thing that stops it is hitting `MAX_PATH` — a state relying on
/// an accidental brake. When it regresses to a condition where the brake does not work (the origin
/// is short / it is moved to the `\\?\` form in the future), calling it plainly would hang the
/// whole test, which becomes "never ends" rather than "failed", and the cause cannot be read in CI.
fn collect_from_local(top: Vec<SourceItem>) -> Collected {
    let fs: Arc<dyn FileSystem> = Arc::new(LocalFileSystem::new());

    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false));
        let _ = tx.send(out);
    });
    let out: Result<Collected, AppError> = rx
        .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
        .expect("collection never returned: followed reparse points into a junction cycle (#1535)");
    handle.join().unwrap();
    out.expect("collection succeeds")
}

/// One top-level item (a folder). A folder on the local FS is `FileType::Directory` in enumeration
/// too.
fn top_dir(rel_name: &str, path: &Path) -> SourceItem {
    SourceItem {
        path: path.to_path_buf(),
        rel_dir: String::new(),
        name: rel_name.to_string(),
        size: 0,
        file_type: FileType::Directory,
        subkind: None,
    }
}

/// Extracts the relative display names in a form independent of the enumeration order (sorted).
/// The order `FindFirstFileW` returns is the directory's internal order, not something a test can
/// decide.
fn sorted_names(out: &Collected) -> Vec<String> {
    let mut names: Vec<String> = out.entries.iter().map(|e| e.rel_name.clone()).collect();
    names.sort();
    names
}

/// Builds a tree with one junction inside `root/inner` that points to `root` itself (= an
/// ancestor). Returns `(TempDir, root)`. The `TempDir` disappears unless kept alive.
fn tree_with_ancestor_junction() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    let inner = root.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("f.txt"), b"x").unwrap();
    make_junction(&inner.join("up"), &root);
    (tmp, root)
}

/// Does not descend into a junction underneath, and does not put it in the descriptors either.
///
/// Without the guard it would go on deepening without limit as `root\inner\up\inner\up\...`, and
/// would not end until it hits `MAX_PATH` (42 levels as measured in #1516).
#[test]
fn descendant_junction_is_not_descended() {
    let (_tmp, root) = tree_with_ancestor_junction();

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\inner", "root\\inner\\f.txt"],
        "neither the junction itself nor what is under it goes into the descriptors"
    );
    assert_eq!(
        out.retained_tops,
        vec![0],
        "the fact of omission is attributed to the top-level item it came from (so an external MOVE does not delete the source)"
    );
}

/// For a selection without links, `retained_tops` is empty — that is, deleting the source of an
/// external MOVE is done as before. If this does not come out empty, even drags unrelated to links
/// could no longer be moved.
#[test]
fn tree_without_links_reports_no_retained_tops() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("f.txt"), b"x").unwrap();

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\sub", "root\\sub\\f.txt"]
    );
    assert!(out.retained_tops.is_empty());
}

/// **The omission is attributed only to "the top-level item that contained the link".** Even if
/// one of several selected items holds a link, the other top-level items were carried completely,
/// so they may be deleted by an external MOVE. It also confirms that an omission at a deep level is
/// attributed by tracing back to the originating top-level item.
#[test]
fn retained_tops_names_only_the_affected_top() {
    let (_tmp, root) = tree_with_ancestor_junction();
    let clean = root.parent().unwrap().join("clean");
    std::fs::create_dir_all(&clean).unwrap();
    std::fs::write(clean.join("g.txt"), b"y").unwrap();

    let out = collect_from_local(vec![top_dir("clean", &clean), top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec![
            "clean",
            "clean\\g.txt",
            "root",
            "root\\inner",
            "root\\inner\\f.txt"
        ]
    );
    assert_eq!(
        out.retained_tops,
        vec![1],
        "the omission happened two levels below index 1 (root). Index 0 (clean) is not involved"
    );
}

/// If the top-level item the user grabbed is a junction, descend one level (the case where the
/// user chose the link on purpose).
#[test]
fn top_level_junction_is_descended_once() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("target");
    std::fs::create_dir_all(target.join("sub")).unwrap();
    std::fs::write(target.join("a.txt"), b"aa").unwrap();
    std::fs::write(target.join("sub").join("deep.bin"), b"bbb").unwrap();
    let link = tmp.path().join("link");
    make_junction(&link, &target);

    let out = collect_from_local(vec![top_dir("link", &link)]);

    assert_eq!(
        sorted_names(&out),
        vec!["link", "link\\a.txt", "link\\sub", "link\\sub\\deep.bin"],
        "the contents of the link target are handed over (the relative names start from the display name of the link)"
    );
}

/// Even if a junction pointing to an ancestor is **chosen as a top-level item**, it ends
/// finitely. The children one level down go through the guard again, so it stops at `up` → `root`
/// → `inner` → (`up` is dropped).
#[test]
fn top_level_ancestor_junction_terminates() {
    let (_tmp, root) = tree_with_ancestor_junction();
    let link = root.join("inner").join("up");

    let out = collect_from_local(vec![top_dir("up", &link)]);

    assert_eq!(
        sorted_names(&out),
        vec!["up", "up\\inner", "up\\inner\\f.txt"],
        "a child junction one level down is dropped"
    );
}

/// A file symlink is also dropped from underneath. This is to avoid transferring the real entity
/// twice, and matches the rule for folder links (it is rejected both as `FileType::Symlink` and as
/// an attribute bit).
///
/// Creating a symlink needs a privilege, so it is skipped in an environment without one. The
/// junction-side tests always run, so this alone can never make the whole thing green.
#[test]
fn descendant_file_symlink_is_skipped() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let real = root.join("real.txt");
    std::fs::write(&real, b"real").unwrap();
    if !try_file_symlink(&root.join("link.txt"), &real) {
        return;
    }

    let out = collect_from_local(vec![top_dir("root", &root)]);

    assert_eq!(
        sorted_names(&out),
        vec!["root", "root\\real.txt"],
        "the link is not put in the descriptors (the real entity is handed over only once)"
    );
}
