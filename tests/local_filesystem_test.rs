//! Confirms that `LocalFileSystem` can be driven through the public API **from outside the
//! crate** (#713).
//!
//! The detailed behavior of each operation is covered by the unit tests in
//! `src/infrastructure/local_filesystem/tests.rs`. What is pinned here is the one point invisible
//! from the unit tests: "an external crate can assemble a series of file operations using only the
//! public paths of `nextfiler::`". When the visibility of a trait or type is lowered (stripping
//! `pub`, making a module private), the tests inside src keep passing through `use super::*`, and
//! only this test fails to compile.

use nextfiler::domain::file_system::{FileSystem, WritableFileSystem, collect_directory};
use nextfiler::domain::job_ui::{ConflictResolver, NoopJobUiDelegate};
use nextfiler::infrastructure::com_scope::ComScope;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;
use nextfiler::tests::recycle_bin::{self, Recycled};

/// Goes through create → list → copy → delete once using only the public API.
#[test]
fn public_api_drives_local_filesystem_round_trip() {
    let _com = ComScope::new();
    let temp_dir = recycle_bin::temp_dir();
    let root = temp_dir.path();
    let fs = LocalFileSystem::new();

    // WritableFileSystem: create
    let sub_dir = fs
        .create_dir(root, "smoke", None)
        .expect("Failed to create dir");
    let file_path = fs
        .create_file(&sub_dir, "smoke.txt", None)
        .expect("Failed to create file");

    // FileSystem: existence check, single-item retrieval, listing
    assert!(fs.exists(&file_path));
    assert_eq!(
        fs.get_item(&file_path).expect("Failed to get item").name,
        "smoke.txt"
    );
    let items = collect_directory(&fs, &sub_dir).expect("Failed to list directory");
    // 2 entries: `..` (the parent directory itself) and the created file
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.name == "smoke.txt"));

    // WritableFileSystem + domain::job_ui: a transfer with conflict resolution
    let dest_dir = fs
        .create_dir(root, "dest", None)
        .expect("Failed to create dest dir");
    let noop = NoopJobUiDelegate;
    let mut conflict = ConflictResolver::new(&noop, false);
    fs.copy_items(
        std::slice::from_ref(&file_path),
        None,
        None,
        &dest_dir,
        None,
        &mut conflict,
        None,
        None,
    )
    .expect("Failed to copy");
    assert!(fs.exists(&dest_dir.join("smoke.txt")));

    // WritableFileSystem: delete. It goes into the real Recycle Bin, so the guard's `Drop` takes
    // care of reclaiming (#1786).
    let (_trash, deleted) = Recycled::send(&fs, std::slice::from_ref(&file_path));
    deleted.expect("Failed to delete file");
    assert!(!fs.exists(&file_path));
}
