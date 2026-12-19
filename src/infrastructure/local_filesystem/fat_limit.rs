//! The per-file size limit of the FAT family (#3375).
//!
//! A FAT or FAT32 volume holds a file of at most 4 GiB - 1 byte (`0xFFFF_FFFF`). Measured on a
//! FAT32 virtual disk with a file of 4 GiB + 1 byte:
//!
//! | Route | Result |
//! | --- | --- |
//! | Local to local through `IFileOperation` without confirmation (`FOF_NOERRORUI`) | The list had only "0x8027000D" (`COPYENGINE_E_FILE_TOO_LARGE`) |
//! | Our own write (`LocalFileSystem::open_write`) | About 4 GB were written, then OS error 112 (`ERROR_DISK_FULL`, misleading), and a half file of about 4 GB stayed at the destination |
//! | Extracting an archive | About 4 GB were written, then OS error 112 in an error dialog; the extraction stopped there |
//! | `SetLength(4 GiB)` | `ERROR_DISK_FULL` |
//! | `SetLength(4 GiB - 1)` | Succeeds |
//!
//! So a file that cannot fit is refused **before the first byte is written**, per file, with its
//! own wording. Both writers then keep their rule of stopping at the first failure (the owner's
//! decision): a transfer lists the file as failed and the items after it as not attempted, which
//! Retry carries; an extraction shows a modal naming the entry. [`check_fits`] takes only the
//! destination folder, the name and the length, so both writers call it. A length that is not
//! known in advance (`None`) is not judged, and such a write still ends in OS error 112.

use std::path::Path;

use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
use windows::core::HSTRING;

use crate::domain::error::AppError;

/// The largest file a FAT / FAT32 volume can hold.
pub const FAT_MAX_FILE_LEN: u64 = 0xFFFF_FFFF;

/// Whether a file of `len` bytes cannot be held by a volume of `file_system` (`FAT` / `FAT32`;
/// exFAT, NTFS, ReFS and the others have no such limit).
pub fn exceeds_limit(file_system: &str, len: u64) -> bool {
    (file_system.eq_ignore_ascii_case("FAT") || file_system.eq_ignore_ascii_case("FAT32"))
        && len > FAT_MAX_FILE_LEN
}

/// The file system name of the volume holding `dir`. `None` if it cannot be obtained (then no
/// judgment is made and the write goes on as before).
///
/// A `subst` drive (what the app's drive assignment creates) is read as its real folder first:
/// it is not a mount point of a volume, so `GetVolumePathNameW` fails on it (the same as
/// `resource_key`), and a FAT32 folder reached through an assigned letter would skip the check
/// (PR#3433 review P2).
pub(crate) fn file_system_of(dir: &Path) -> Option<String> {
    let dir = crate::infrastructure::dos_device::resolve_subst_chain(dir);
    let dir = HSTRING::from(dir.as_os_str());
    let mut root = [0u16; 261];
    // SAFETY: `dir` is null-terminated UTF-16 and `root` is a MAX_PATH+1 destination.
    unsafe { GetVolumePathNameW(&dir, &mut root) }.ok()?;
    let mut name = [0u16; 261];
    // SAFETY: `root` was filled null-terminated above; `name` is a MAX_PATH+1 destination. The
    //         other outputs are not needed.
    unsafe {
        GetVolumeInformationW(
            windows::core::PCWSTR(root.as_ptr()),
            None,
            None,
            None,
            None,
            Some(&mut name),
        )
    }
    .ok()?;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..len])).filter(|n| !n.is_empty())
}

/// Refuses a file of `len` bytes named `name` that the volume of `dir` cannot hold.
/// The OS is not asked when `len` is unknown or within the limit.
pub fn check_fits(dir: &Path, name: &str, len: Option<u64>) -> Result<(), AppError> {
    #[cfg(test)]
    if let Some(forced) = test_override::current() {
        return check_fits_with(dir, name, len, |_| Some(forced));
    }
    check_fits_with(dir, name, len, file_system_of)
}

/// A test-only replacement of the volume query, so the wiring of the callers can be guarded in CI
/// without a FAT32 volume. It is per thread, so parallel tests do not see each other's.
#[cfg(test)]
pub(crate) mod test_override {
    use std::cell::RefCell;

    thread_local! {
        static FORCED: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(super) fn current() -> Option<String> {
        FORCED.with(|f| f.borrow().clone())
    }

    /// Makes `check_fits` see `file_system` as the destination's file system on this thread until
    /// dropped.
    pub(crate) struct ForcedFileSystem(Option<String>);

    impl ForcedFileSystem {
        pub(crate) fn new(file_system: &str) -> Self {
            Self(FORCED.with(|f| f.borrow_mut().replace(file_system.to_string())))
        }
    }

    impl Drop for ForcedFileSystem {
        fn drop(&mut self) {
            FORCED.with(|f| *f.borrow_mut() = self.0.take());
        }
    }
}

fn check_fits_with(
    dir: &Path,
    name: &str,
    len: Option<u64>,
    query: impl FnOnce(&Path) -> Option<String>,
) -> Result<(), AppError> {
    let Some(len) = len.filter(|&l| l > FAT_MAX_FILE_LEN) else {
        return Ok(());
    };
    match query(dir) {
        Some(file_system) if exceeds_limit(&file_system, len) => {
            Err(AppError::FileTooLargeForFileSystem {
                name: name.to_string(),
                file_system,
            })
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails when: the boundary moves (`>=`), or exFAT / NTFS count as FAT.
    #[test]
    fn exceeds_limit_boundary() {
        for fs in ["FAT32", "FAT", "fat32"] {
            assert!(!exceeds_limit(fs, 0xFFFF_FFFF), "{fs}");
            assert!(exceeds_limit(fs, 0x1_0000_0000), "{fs}");
        }
        for fs in ["exFAT", "NTFS", "ReFS"] {
            assert!(!exceeds_limit(fs, 0x1_0000_0000), "{fs}");
        }
    }

    /// Fails when: the OS is asked for an unknown or small length.
    #[test]
    fn check_fits_does_not_ask_for_small_or_unknown_lengths() {
        for len in [None, Some(0), Some(0xFFFF_FFFF)] {
            let r = check_fits_with(Path::new("W:\\"), "a", len, |_| panic!("asked"));
            assert!(r.is_ok());
        }
    }

    /// Fails when: a large file is let through to FAT32, or refused elsewhere.
    #[test]
    fn check_fits_refuses_a_large_file_on_fat32() {
        let big = Some(0x1_0000_0000);
        let r = check_fits_with(Path::new("W:\\"), "a.bin", big, |_| Some("FAT32".into()));
        match r {
            Err(AppError::FileTooLargeForFileSystem { name, file_system }) => {
                assert_eq!(name, "a.bin");
                assert_eq!(file_system, "FAT32");
            }
            other => panic!("{other:?}"),
        }
        assert!(check_fits_with(Path::new("W:\\"), "a", big, |_| Some("NTFS".into())).is_ok());
        assert!(check_fits_with(Path::new("W:\\"), "a", big, |_| None).is_ok());
    }

    /// Fails when: `open_write` does not call `check_fits` (then the file is created, or the
    /// error is not the dedicated one), or calls it after creating the file.
    #[test]
    fn open_write_on_fat32_refuses_before_creating() {
        use super::test_override::ForcedFileSystem;
        use crate::domain::file_system::WritableFileSystem;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("big.bin");
        let fs = crate::infrastructure::local_filesystem::LocalFileSystem::new();
        let _forced = ForcedFileSystem::new("FAT32");
        let r = fs.open_write(&target, Some(0x1_0000_0000), None, None);
        assert!(
            matches!(r, Err(AppError::FileTooLargeForFileSystem { .. })),
            "{:?}",
            r.err()
        );
        assert!(!target.exists(), "the file must not be created");
        let ok = fs.open_write(&target, Some(0xFFFF_FFFF), None, None);
        assert!(ok.is_ok(), "{:?}", ok.err());
    }

    /// A fresh folder of this test's own inside the FAT32 folder the user named, so that nothing
    /// the user already keeps there is overwritten or removed (PR#3433 review P2). It is removed
    /// with what the test created when dropped.
    fn own_scratch(var: &str) -> tempfile::TempDir {
        let Some(dir) = std::env::var_os(var) else {
            panic!("{var} is not set: nothing was measured");
        };
        tempfile::tempdir_in(dir).expect("a scratch folder inside the FAT32 folder")
    }

    /// Needs a FAT32 folder in `NEXTFILER_TEST_FAT32_DIR`; panics without it.
    #[test]
    #[ignore = "needs a FAT32 folder in NEXTFILER_TEST_FAT32_DIR"]
    fn open_write_refuses_a_large_file_on_a_real_fat32() {
        use crate::domain::file_system::WritableFileSystem;
        let scratch = own_scratch("NEXTFILER_TEST_FAT32_DIR");
        let target = scratch.path().join("nf3375.bin");
        let fs = crate::infrastructure::local_filesystem::LocalFileSystem::new();
        let r = fs.open_write(&target, Some(0x1_0000_0000), None, None);
        assert!(matches!(r, Err(AppError::FileTooLargeForFileSystem { .. })));
        assert!(!target.exists(), "the file must not be created");
        let ok = fs.open_write(&target, Some(0xFFFF_FFFF), None, None);
        assert!(ok.is_ok());
    }

    /// Needs a FAT32 folder in `NEXTFILER_TEST_FAT32_DIR` and, in `NEXTFILER_TEST_BIG_ZIP`, a zip
    /// whose first file entry is larger than 4 GiB - 1 byte; panics without them.
    ///
    /// Fails when: the extraction writes before refusing (the measured failure ran about 4 GB and
    /// ended in OS error 112), or leaves anything of the entry behind.
    #[test]
    #[ignore = "needs NEXTFILER_TEST_FAT32_DIR and NEXTFILER_TEST_BIG_ZIP"]
    fn extraction_refuses_a_large_entry_on_a_real_fat32() {
        let Some(zip) = std::env::var_os("NEXTFILER_TEST_BIG_ZIP") else {
            panic!("NEXTFILER_TEST_BIG_ZIP is not set: nothing was measured");
        };
        let scratch = own_scratch("NEXTFILER_TEST_FAT32_DIR");
        let dest = scratch.path();
        let started = std::time::Instant::now();
        let r = crate::infrastructure::local_filesystem::archive::extract_items(
            Path::new(&zip),
            dest,
            None,
            65001,
            None,
            Default::default(),
            None,
            None,
        );
        let elapsed = started.elapsed();
        let left: Vec<_> = std::fs::read_dir(dest).unwrap().flatten().collect();
        assert!(
            matches!(r, Err(AppError::FileTooLargeForFileSystem { .. })),
            "{r:?}"
        );
        assert!(left.is_empty(), "left behind: {left:?}");
        assert!(elapsed.as_secs() < 5, "refused only after {elapsed:?}");
    }
}
