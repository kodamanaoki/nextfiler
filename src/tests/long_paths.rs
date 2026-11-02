//! Building the material for paths longer than `MAX_PATH`(260) (#1327).
//!
//! Long-path checks do not close within one module — the local FS enumeration, attributes and
//! timestamps, watching, archives, and the Authenticode entity query each have their own Win32
//! call site. The way to build the material is put here once, and the checks are placed **next to
//! the unit under test**.

use std::path::{Path, PathBuf};

/// Creates and returns a real directory dug down until it exceeds `MAX_PATH`.
///
/// What is returned is a path in the **ordinary form** (`\\?\` is not attached). This is the form
/// the app holds, and it makes the premise itself, that the conversion happens only inside the
/// Win32 call sites, into the material.
///
/// It digs one level at a time because each step can be created even with an ordinary API as long
/// as it is within `MAX_PATH` (`std::fs` makes it verbatim internally, so in fact either works,
/// but the building of the material is kept independent of the check target).
pub fn deep_dir(root: &Path) -> PathBuf {
    let mut deep = root.to_path_buf();
    let seg = "s".repeat(40);
    while deep.as_os_str().len() < 300 {
        deep.push(&seg);
        std::fs::create_dir(&deep).expect("create_dir");
    }
    assert!(
        deep.to_string_lossy().chars().count() > 260,
        "premise: over MAX_PATH ({} characters)",
        deep.to_string_lossy().chars().count()
    );
    deep
}
