//! Splitting and joining in real folders whose name rule differs (#3395).
//!
//! Real folders are used because the rule is read from the folder (the case-sensitivity attribute
//! of NTFS), which a mock can only imitate.

use super::*;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::infrastructure::local_filesystem::query::set_case_sensitive;

fn split_whole(fs: &LocalFileSystem, dir: &Path, name: &str) -> Result<Vec<PathBuf>, AppError> {
    let len = std::fs::metadata(dir.join(name)).unwrap().len();
    split_file(
        fs,
        &dir.join(name),
        name,
        dir,
        len,
        len.max(1) * 10,
        "big",
        None,
        None,
    )
}

/// Splits `a.bin` and joins `a.bin.001` in a really case-sensitive folder that already holds
/// `A.bin.001`.
///
/// Fails when: `A.bin.001` blocks the split of `a.bin`, is mixed into the join, or is changed.
#[test]
fn split_and_join_in_a_real_case_sensitive_folder() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    if !set_case_sensitive(dir, true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return;
    }
    std::fs::write(dir.join("A.bin.001"), b"other").unwrap();
    std::fs::write(dir.join("a.bin"), b"payload").unwrap();
    let fs = LocalFileSystem::new();

    let parts = split_whole(&fs, dir, "a.bin").expect("A.bin.001 is another file here");
    assert_eq!(parts, vec![dir.join("a.bin.001")]);

    let joined = join_files(&fs, "a.bin.001", dir, "a.out", None, None).expect("joins");
    assert_eq!(std::fs::read(joined).unwrap(), b"payload");
    assert_eq!(std::fs::read(dir.join("A.bin.001")).unwrap(), b"other");
}

/// In an ordinary folder only a name that Windows takes as the same one blocks a split.
///
/// Fails when: the Kelvin sign (U+212A) is folded onto `k` (a lowercase key would call it a
/// collision, although Windows keeps them apart), or an ASCII upper-case `K.bin.001` stops being a
/// collision.
#[test]
fn split_in_an_ordinary_folder_keeps_kelvin_and_k_apart() {
    let kelvin = tempfile::tempdir().unwrap();
    std::fs::write(kelvin.path().join("\u{212A}.bin.001"), b"x").unwrap();
    std::fs::write(kelvin.path().join("k.bin"), b"payload").unwrap();
    let fs = LocalFileSystem::new();
    split_whole(&fs, kelvin.path(), "k.bin").expect("Kelvin is not k to Windows");

    let upper = tempfile::tempdir().unwrap();
    std::fs::write(upper.path().join("K.bin.001"), b"x").unwrap();
    std::fs::write(upper.path().join("k.bin"), b"payload").unwrap();
    let err = split_whole(&fs, upper.path(), "k.bin").expect_err("K.bin.001 is k.bin.001");
    assert!(
        matches!(err, AppError::AlreadyExists(ref n) if n == "k.bin.001"),
        "{err:?}"
    );
}
