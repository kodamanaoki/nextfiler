//! Shared processing that writes the real entity of a virtual file system (cloud / archive /
//! remote) out to a temporary file (#849 / #1062).
//!
//! Some Win32 shell APIs **accept only real file paths** (`IInitializeWithFile` of
//! `IPreviewHandler`, `IPersistFile::Load` for reading a `.lnk`, etc.). To apply them to an item of
//! a virtual file system, there is no choice but to bring it down to local storage first.
//!
//! This module's job is to confine the output to directly under the temporary directory, and the
//! caller **keeps the returned `TempDir` until it is done using it** (dropping it removes the whole
//! directory).

use crate::domain::error::AppError;
use std::path::PathBuf;

/// Writes the bytes into a temporary directory under the fixed name `<stem>.<ext_bare>` and
/// returns `(directory guard, the path written)`.
///
/// To keep the extension, it creates a temporary directory rather than a
/// `tempfile::NamedTempFile` (which has a random name and no extension). Many shell APIs decide
/// what the target is from its extension, and without it the file is not interpreted.
///
/// **Never pass a name that comes from a virtual file system as `stem` / `ext_bare`.** If an
/// archive entry name or the like contains a path component such as `..\\..\\target`, the file
/// could be written outside the temporary directory. The caller must pass only verified fixed
/// values (literals or `LinkKind::extension()`).
pub fn spill_to_temp(
    bytes: &[u8],
    stem: &str,
    ext_bare: &str,
) -> Result<(tempfile::TempDir, PathBuf), AppError> {
    let dir = tempfile::tempdir().map_err(AppError::Io)?;
    let file_path = dir.path().join(format!("{stem}.{ext_bare}"));
    std::fs::write(&file_path, bytes).map_err(AppError::Io)?;
    Ok((dir, file_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The output is always confined to `<stem>.<ext>` directly under the temporary directory.
    #[test]
    fn spill_to_temp_uses_fixed_safe_basename_in_tempdir() {
        let (dir, path) = spill_to_temp(b"data", "preview", "pdf").expect("spill ok");
        assert_eq!(
            path.file_name().unwrap(),
            std::ffi::OsStr::new("preview.pdf")
        );
        assert_eq!(path.parent().unwrap(), dir.path());
        assert!(path.starts_with(dir.path()));
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
    }

    /// Dropping the guard removes the whole temporary directory (the caller keeps it while in use).
    #[test]
    fn dropping_guard_removes_the_directory() {
        let (dir, path) = spill_to_temp(b"data", "link", "lnk").expect("spill ok");
        let dir_path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
        assert!(!dir_path.exists());
    }
}
