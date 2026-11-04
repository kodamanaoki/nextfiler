//! Atomically replaces an existing file with the contents of a temporary file written in the same
//! folder.
//!
//! Used by writing to an archive (#1477) and by image rotation (#2016). Both take the form "write
//! the new contents to the end, then swap them in with `ReplaceFileW` just once", so even if it
//! fails midway the original file does not change by a single byte. `ReplaceFileW` carries the
//! attributes, ACL, creation time and alternate data streams of the replaced file over to the new
//! contents (and, unlike overwriting with `open_overwrite_existing`, a failure in the middle of
//! writing cannot corrupt the original).
//!
//! Only this module holds the cleanup on failure (restoring from the backup name). The wording
//! "the replacement failed" shown to the user is the caller's domain, so how to build the error is
//! passed to [`replace_file_with`].

use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::local_filesystem::write_denied::admin_required_or;
use crate::infrastructure::win32_path;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The gateway for calling `ReplaceFileW` / `MoveFileExW`. A failure is a Win32 error code (0 if
/// it cannot be obtained). It can be swapped out so that the cleanup on failure can be tested.
pub(crate) trait ReplaceOps {
    fn replace(&self, target: &Path, replacement: &Path, backup: &Path) -> Result<(), u32>;
    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32>;
}

/// The production implementation (calls Win32).
pub(crate) struct Win32ReplaceOps;

/// Extracts the Win32 error from an `HRESULT_FROM_WIN32` (0x8007xxxx).
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr >> 16 == 0x8007 { hr & 0xFFFF } else { 0 }
}

impl ReplaceOps for Win32ReplaceOps {
    fn replace(&self, target: &Path, replacement: &Path, backup: &Path) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
        use windows::core::PCWSTR;

        let target = win32_path::file_api_wide(target);
        let source = win32_path::file_api_wide(replacement);
        let backup = win32_path::file_api_wide(backup);
        // SAFETY: All are NUL-terminated UTF-16, and `target` / `source` / `backup` stay alive
        // during the call.
        unsafe {
            ReplaceFileW(
                PCWSTR(target.as_ptr()),
                PCWSTR(source.as_ptr()),
                PCWSTR(backup.as_ptr()),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                None,
                None,
            )
        }
        .map_err(|e| win32_code(&e))
    }

    fn move_file(&self, from: &Path, to: &Path, replace_existing: bool) -> Result<(), u32> {
        use windows::Win32::Storage::FileSystem::{
            MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        use windows::core::PCWSTR;

        let from = win32_path::file_api_wide(from);
        let to = win32_path::file_api_wide(to);
        let flags = if replace_existing {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVE_FILE_FLAGS(0)
        };
        // SAFETY: Both are NUL-terminated UTF-16, and `from` / `to` stay alive during the call.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) }
            .map_err(|e| win32_code(&e))
    }
}

pub(crate) const ERROR_UNABLE_TO_MOVE_REPLACEMENT: u32 = 1176;
pub(crate) const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: u32 = 1177;

/// A backup name in the same folder that does not exist yet (only decides the name, does not create
/// it).
fn backup_path(target: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".~nfbak{}-{nanos}", std::process::id()));
    target.with_file_name(name)
}

fn remove_backup(backup: &Path) {
    if let Err(e) = std::fs::remove_file(backup)
        && e.kind() != io::ErrorKind::NotFound
    {
        log::warn!("Could not delete the backup of the replacement: {backup:?}: {e}");
    }
}

/// Replaces `target` with the contents of `replacement`.
///
/// Calls `ReplaceFileW` with a backup name. Without one, on 1176 the original file is already gone,
/// and the Drop of the temporary file right after loses both old and new. On success `replacement`
/// is gone.
///
/// `failed` is the error that tells the user "it could not be replaced (the original is
/// untouched)". It is returned for in-use (32), 1175/1176, and 1177 where even the restore
/// failed. Access denied (5) is mapped to `WriteAccessDenied` (naming `target`) for a local
/// location, and stays `failed` for a network location.
pub(crate) fn replace_file_with(
    target: &Path,
    replacement: tempfile::TempPath,
    ops: &dyn ReplaceOps,
    failed: &dyn Fn() -> AppError,
) -> Result<(), AppError> {
    let backup = backup_path(target);
    match ops.replace(target, &replacement, &backup) {
        Ok(()) => {
            let _ = replacement.keep();
            remove_backup(&backup);
            Ok(())
        }
        // The original file remains under the backup name, and the new contents under the temporary
        // name.
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => {
            if ops.move_file(&replacement, target, true).is_ok() {
                let _ = replacement.keep();
                remove_backup(&backup);
                return Ok(());
            }
            if ops.move_file(&backup, target, false).is_err() {
                log::error!(
                    "Could not replace the file and could not restore it. The original contents remain as a backup: {backup:?}"
                );
            }
            Err(failed())
        }
        // When a backup is specified, both files keep their original names (the original is
        // untouched).
        Err(ERROR_UNABLE_TO_MOVE_REPLACEMENT) => Err(failed()),
        Err(code) => {
            // Neither file has changed. If a backup name was made (only when the original exists),
            // delete it.
            if target.exists() {
                remove_backup(&backup);
            }
            match code {
                // ERROR_ACCESS_DENIED. Returned for a file with the read-only attribute (in use is
                // 32; measured in #2710). For a local location it is mapped to a write denial, and
                // a network location keeps the previous wording.
                5 => match admin_required_or(AppError::Io(io::Error::from_raw_os_error(5)), target)
                {
                    denied @ AppError::WriteAccessDenied(_) => Err(denied),
                    _ => Err(failed()),
                },
                // ERROR_SHARING_VIOLATION / ERROR_UNABLE_TO_REMOVE_REPLACED
                32 | 1175 => Err(failed()),
                0 => Err(AppError::Io(
                    ErrorDetail::with_diagnostic("error-detail-replace-failed", "ReplaceFileW")
                        .into_io(io::ErrorKind::Other),
                )),
                code => Err(AppError::Io(io::Error::from_raw_os_error(code as i32))),
            }
        }
    }
}
