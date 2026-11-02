//! Building the material for abnormal names (a trailing period / space, a bare reserved device
//! name) (#1706).
//!
//! # Do not create them by passing an ordinary-form path to `std::fs`
//!
//! `File::create(r"C:\dir\dot.")` **succeeds**, but what gets created is `dot`, not `dot.`
//! (measured. The ordinary namespace drops the trailing period). A test that thinks it "created"
//! something in that form turns green without handling a single abnormal name. When creating them
//! here, always go through
//! [`win32_path::exact_path`](crate::infrastructure::win32_path::exact_path), and check right
//! after creation that **the name that came out is that name in its real spelling**.
//!
//! Only reserved device names (such as `CON`) get a real entity even in the ordinary form (with a
//! full path it does not turn into the device. Measured), but there is no reason to have two
//! routes, so they are aligned to the same entry point.
//!
//! # Cleanup can be left to `TempDir`
//!
//! `remove_dir_all` on the parent directory can delete everything even if `dot.` or `space ` is
//! inside (measured. The recursive deletion of std descends by names relative to the parent's
//! handle, so it does not pass through the normalization of the ordinary namespace). A test that
//! built the material never leaves leftovers in `%TEMP%` (#1708).

use crate::infrastructure::win32_path;
use std::path::{Path, PathBuf};

/// Creates a file with an abnormal name and returns the path in the **ordinary form**.
///
/// What is returned has the same form that the app receives from a listing (`FindFirstFileW`).
/// It makes the app's premise that `\\?\` is attached only inside the Win32 call sites into the
/// material as it is.
pub fn create_file(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::File::create(win32_path::exact_path(&path))
        .unwrap_or_else(|e| panic!("cannot create {path:?}: {e}"));
    assert_named(dir, name);
    path
}

/// Creates a directory with an abnormal name and returns the path in the **ordinary form**.
pub fn create_dir(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir(win32_path::exact_path(&path))
        .unwrap_or_else(|e| panic!("cannot create {path:?}: {e}"));
    assert_named(dir, name);
    path
}

/// Whether an entity with that name exists. It queries in a form that points at the name itself.
///
/// `Path::exists()` / `std::fs::metadata` resolve in the ordinary namespace, so they cannot be
/// used — a query for `dot.` turns into `dot` and answers **whether a different item exists**.
pub fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(win32_path::exact_path(path)).is_ok()
}

/// Lists the names that really exist in a directory (in their real spelling).
pub fn real_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(win32_path::exact_path(dir))
        .unwrap_or_else(|e| panic!("cannot enumerate {dir:?}: {e}"))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Checks that what was created exists **under that name** (that it did not silently turn into
/// something else through normalization).
fn assert_named(dir: &Path, name: &str) {
    let names = real_names(dir);
    assert!(
        names.iter().any(|n| n == name),
        "not created under the name {name:?} (what exists is {names:?})"
    );
}
