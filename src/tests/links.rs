//! A helper that creates reparse points (junctions / symbolic links) from tests (#1402 / #1516).
//!
//! An implementation that follows a link either **destroys the real data at the link target** or
//! **never terminates because of a junction cycle**. Both can be reproduced only with a "real
//! link" — the local file system returns a junction as `FileType::Directory` +
//! `FILE_ATTRIBUTE_REPARSE_POINT`, so even setting only the attribute bit in a mock cannot
//! confirm that "the enumeration really returns it that way".
//!
//! Note that there are two stages depending on how the link is made:
//!
//! - **Junctions** need no privilege, so they can always be created even in CI. A creation
//!   failure is a broken environment, so it panics (if it were a skip, the tests would turn green
//!   without verifying any real entity).
//! - **Symbolic links** need `SeCreateSymbolicLinkPrivilege` (administrator rights or developer
//!   mode). In an environment where they cannot be created, they are skipped. The junction side
//!   always runs, so the whole suite cannot turn green by skipping alone.
//!
//! It is placed here, as with `zip_fixtures`, so that the safety verification of destructive
//! operations (`infrastructure::local_filesystem::reparse_point_tests`) and the scan guard of a
//! cross-FS copy (`application::job_manager_test::cross_fs_reparse_tests`) can use the same links
//! as material.

use std::path::Path;
use std::process::Command;

/// Creates a directory junction. It needs no privilege, so failing to create it panics as a
/// broken environment.
pub fn make_junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args([
            "/c",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .output()
        .expect("failed to launch mklink /J");
    assert!(
        is_reparse_point(link),
        "could not create the junction (it needs no privilege, so the environment is broken): {} status={} stdout={} stderr={}",
        link.display(),
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

/// Creates a directory symbolic link. Returns `false` (skip) if the privilege is missing.
pub fn try_dir_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: an environment that cannot create directory symbolic links ({e})");
            false
        }
    }
}

/// Creates a file symbolic link. Returns `false` (skip) if the privilege is missing.
pub fn try_file_symlink(link: &Path, target: &Path) -> bool {
    match std::os::windows::fs::symlink_file(target, link) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skip: an environment that cannot create file symbolic links ({e})");
            false
        }
    }
}

/// Whether the path itself is a reparse point (decided without following it).
pub fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
            m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        })
        .unwrap_or(false)
}

/// Whether the link itself is gone (`exists()` follows the link, so look with `symlink_metadata`,
/// which does not).
pub fn link_is_gone(link: &Path) -> bool {
    std::fs::symlink_metadata(link).is_err()
}

/// Sets a **synthetic** reparse point with the given reparse tag on a file or an **empty**
/// folder (#2402).
///
/// When setting it on a folder, the folder must be empty (`FSCTL_SET_REPARSE_POINT` rejects a
/// folder with contents with `ERROR_DIR_NOT_EMPTY` (145)). Contents cannot be created after
/// setting it either (there is no responsible filter, so both enumeration and creation give
/// 1920; both measured on 2026-10-04 with a DFS tag). Real examples for folders are
/// `folder_size_job_skips_synthetic_opaque_reparse_folders` of #2409 (DFS link, HSM folders).
///
/// Material for measuring how Microsoft tags such as deduplication (`0x8000_0013`) and AF_UNIX
/// (`0x8000_0023`) look through `list_directory` / `get_item`. The buffer is the tag, the data
/// length, reserved, and 16 bytes of data (a Microsoft tag has the form without a GUID). It can
/// be set without administrator rights. A failure panics as a broken environment.
///
/// **A file with a synthetic tag has no responsible filter, so reading its contents fails with
/// `ERROR_REPARSE_TAG_MISMATCH` and the like (1920). Do not read it.** Cleanup is done by
/// deleting the temp of the location (a non-cloud tag can be deleted).
///
/// **Do not set a Cloud Files tag (the `0x9000xxxA` family).** Even outside a sync root, cldflt
/// itself rejects opening it with 363, and without administrator rights it cannot be deleted,
/// so leftovers remain in `%TEMP%` (measured).
pub fn set_reparse_tag(path: &Path, tag: u32) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let data = [0u8; 16];
    let mut buf = Vec::with_capacity(8 + data.len());
    buf.extend_from_slice(&tag.to_le_bytes());
    buf.extend_from_slice(&(data.len() as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&data);

    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .unwrap_or_else(|e| panic!("cannot open reparse tag target: {} ({e})", path.display()));
        let result = DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr().cast()),
            buf.len() as u32,
            None,
            0,
            None,
            None,
        );
        let _ = CloseHandle(handle);
        result.unwrap_or_else(|e| {
            panic!(
                "FSCTL_SET_REPARSE_POINT({tag:#x}) failed: {} ({e})",
                path.display()
            )
        });
    }
}
