//! Reading, writing and deleting the `Zone.Identifier` (Mark of the Web) stream (#1373).
//!
//! Writing is used to put the mark on a "temporary copy for opening" fetched from a remote (#2896).
//!
//! The meaning given to a zone (the interpretation of `ZoneId=<n>`) is on the
//! [`crate::domain::zone_identifier`] side. This is the layer that hits the OS file API directly,
//! and it lives in infrastructure because of the rule that the domain does not touch the `windows`
//! crate (`docs/dev/development/guide.md`).
//!
//! # Measurements (2026-09-20, Windows 11 26200, NTFS)
//!
//! - `\\?\<path>:Zone.Identifier` can be passed as it is to `GetFileAttributesW` / `CreateFileW`
//!   (read) / `DeleteFileW`. A stream that does not exist gives `ERROR_FILE_NOT_FOUND`.
//! - `DeleteFileW` on the stream of a **read-only file** gives `ERROR_ACCESS_DENIED`. It can be
//!   deleted once `FILE_ATTRIBUTE_READONLY` is removed.
//! - After the stream is deleted, the file body and `LastWriteTime` do not change.
//! - A directory can also get a `Zone.Identifier`, and it can be deleted with the same
//!   `DeleteFileW`.
//! - On non-NTFS (FAT, etc.) the `path:stream` form itself gives `ERROR_INVALID_NAME` (not measured
//!   because this machine has no FAT volume; it is treated as "absent").
//! - **A Cloud Files placeholder is not hydrated** (even when `CreateFileW` (read) and
//!   `DeleteFileW` on the ADS are done for an unhydrated OneDrive item with `attrs=0x501620`,
//!   `RECALL_ON_DATA_ACCESS` stays set and the body is not downloaded). The "Zone" column opens the
//!   stream for every item in the visible range, so this is the key point — showing the column in a
//!   OneDrive folder does not cause the visible items to be downloaded.

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::zone_identifier::ZoneId;
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::win32_path;
use std::path::Path;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_PATH_NOT_FOUND,
    GENERIC_READ, GENERIC_WRITE,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, DeleteFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, ReadFile,
    SetFileAttributesW, WriteFile,
};
use windows::core::{Owned, PCWSTR};

const STREAM_NAME: &str = "Zone.Identifier";

/// Builds the NUL-terminated UTF-16 that points at the `Zone.Identifier` stream of `path`.
///
/// **This is the only place that builds the stream path** (reading, deleting and attribute queries
/// all go through here). It assumes the caller passes an absolute path that has already gone
/// through the equivalent of `local_filesystem::crud::resolved_target`, and this function itself
/// does not normalize (passing a relative path containing `.` / `..` as it is could make the result
/// of the verbatim conversion differ from call to call).
fn stream_wide(path: &Path) -> Vec<u16> {
    let mut wide = win32_path::existing_item_wide(path);
    wide.pop(); // Remove the trailing NUL.
    wide.extend(format!(":{STREAM_NAME}").encode_utf16());
    wide.push(0);
    wide
}

/// If `path` has a `Zone.Identifier`, reads it and returns the zone.
///
/// If it cannot be opened (whether absent, non-NTFS or access denied) it falls to `None` — the
/// column shows only what is "certainly there". A failure after the handle was opened
/// (`ReadFile`) is likewise `None`.
///
/// `path` takes an absolute path that comes from the listing (`RoleItem.path`) as it is. Unlike
/// [`remove`], it does not go through `crud::resolved_target`, because the paths of enumeration
/// results are already absolute paths in the file system boundary form, and a relative path typed
/// by the user or a form containing `.` / `..` does not arrive here.
pub fn read(path: &Path) -> Option<ZoneId> {
    read_stream(path).ok()
}

/// Reads the mark of `path` as the source zone to carry over to a fetched copy (#2896, PR#2905
/// review P2).
///
/// Unlike [`read`], **`None` only when "it was confirmed that there is no mark"** — the stream is
/// absent (`FILE_NOT_FOUND`, or `INVALID_NAME` on non-NTFS) and `path` itself exists. Any other
/// failure (`path` vanished, access denied, a sharing violation, a failed `ReadFile`) and a value
/// that cannot be interpreted fall to [`ZoneId::Internet`]. If failing to read were read as "no
/// mark", then after an archive carrying a mark is moved, a program inside it would launch without
/// a warning.
pub fn read_as_origin(path: &Path) -> Option<ZoneId> {
    match read_stream(path) {
        Ok(ZoneId::Unknown) => Some(ZoneId::Internet),
        Ok(zone) => Some(zone),
        Err(Some(code)) if is_stream_missing(code) && item_exists(path) => None,
        Err(_) => Some(ZoneId::Internet),
    }
}

/// The Win32 errors that mean the mark stream is absent (those from opening the stream).
fn is_stream_missing(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_INVALID_NAME.0
}

/// Whether `path` itself exists (to tell the absence of the stream from the absence of the item).
fn item_exists(path: &Path) -> bool {
    let wide = win32_path::existing_item_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16 and stays alive during the call.
    unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

/// Opens and reads the stream. A failure is returned as a Win32 code (`None` if it cannot be
/// obtained).
fn read_stream(path: &Path) -> Result<ZoneId, Option<u32>> {
    let wide = stream_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16 and stays alive during the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| win32_error_codes::win32_code(&e))?;
    // SAFETY: A handle returned by the `CreateFileW` just above and held by us alone. It is
    // entrusted to a wrapper so that it is always closed on every path out of the function (#2182).
    let handle = unsafe { Owned::new(handle) };

    let mut buf = [0u8; 4096];
    let mut read_len: u32 = 0;
    // SAFETY: `handle` is a valid handle opened just before, and `buf` is a valid buffer.
    unsafe { ReadFile(*handle, Some(&mut buf), Some(&mut read_len), None) }
        .map_err(|e| win32_error_codes::win32_code(&e))?;
    let text = String::from_utf8_lossy(&buf[..read_len as usize]);
    Ok(ZoneId::parse(&text))
}

/// Writes the `Zone.Identifier` stream of `path` with `zone` (#2896). Replaces it if it already
/// exists.
///
/// The body is only `[ZoneTransfer]` and `ZoneId=<n>` (`HostUrl` is not written). `path` is an
/// absolute path already resolved by the caller (the same premise as [`read`]).
pub fn write(path: &Path, zone: ZoneId) -> Result<(), AppError> {
    write_bytes(path, zone.stream_body().as_bytes(), false)
}

/// Writes `body` as the whole `Zone.Identifier` stream of `path`, replacing an existing one.
///
/// With `discard_partial`, a write that fails **after the stream was opened** (and so already
/// created or truncated by `CREATE_ALWAYS`) also removes the stream, so no empty or cut-off mark is
/// left. A failure to open touches nothing, so an existing mark is kept then (PR#3434 review).
fn write_bytes(path: &Path, body: &[u8], discard_partial: bool) -> Result<(), AppError> {
    let wide = stream_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16 and stays alive during the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| AppError::Io(e.into()))?;
    // SAFETY: A handle returned by the `CreateFileW` just above and held by us alone. It is
    // entrusted to a wrapper to prevent forgetting to close it.
    let handle = unsafe { Owned::new(handle) };

    let mut written: u32 = 0;
    // SAFETY: `handle` is a valid handle opened just before, and `body` is a buffer that stays
    // alive during the call.
    let result = unsafe { WriteFile(*handle, Some(body), Some(&mut written), None) }
        .map_err(|e| AppError::Io(e.into()))
        .and_then(|()| {
            // Do not leave a body cut off midway (one missing the digit of `ZoneId=`) as a success.
            if written as usize == body.len() {
                Ok(())
            } else {
                Err(AppError::Io(std::io::Error::from(
                    std::io::ErrorKind::WriteZero,
                )))
            }
        });
    if result.is_err() && discard_partial {
        // Close our handle first: it does not share delete access.
        drop(handle);
        let _ = remove_stream(path);
    }
    result
}

/// The upper bound of a mark read by [`carry_detached`]. A real mark is a few hundred bytes
/// (`ZoneId` plus at most `ReferrerUrl` / `HostUrl`); a larger "mark" is not one, and is left
/// alone.
const MAX_CARRIED_MARK: usize = 64 * 1024;

/// Moves a mark that **was left behind under `from` when its item was renamed to `to`** (#3389).
///
/// On a WSL share (`\\wsl.localhost\…`, measured 2026-12-19) a named stream is stored as a separate
/// file next to the item (Linux sees `a.txt:Zone.Identifier`; Windows lists it with U+F03A in
/// place of the colon), and `x:Zone.Identifier` still opens it as the stream of `x`. A rename — Win32's
/// or the shell's — moves only the item, so the mark stays under the old name and no longer marks
/// anything. File Explorer's own copy writes the mark under the final name, so moving it there
/// gives the same result as Explorer.
///
/// Acts only when `from` itself is gone but `from:Zone.Identifier` still opens — on NTFS the stream
/// is part of the item and has already moved with it, so nothing is found. **A mark whose item
/// still exists is never touched.** The bytes are copied as they are (`HostUrl` and the rest are
/// kept), replacing what `to` had (only a mark left by an earlier, deleted item of the same name
/// can be there: `to` did not exist before the rename), and the mark under `from` is then deleted.
/// If the write fails after `to` was opened, the incomplete mark under `to` is removed; on any
/// failure the one under `from` stays.
///
/// `Ok(true)` if a mark was moved, `Ok(false)` if there was nothing to move.
pub fn carry_detached(from: &Path, to: &Path) -> Result<bool, AppError> {
    if item_exists(from) {
        return Ok(false);
    }
    let body = match read_bytes(from) {
        Ok(body) => body,
        Err(Some(code)) if is_absent(code) => return Ok(false),
        Err(code) => {
            return Err(AppError::Io(match code {
                Some(code) => std::io::Error::from_raw_os_error(code as i32),
                None => std::io::Error::from(std::io::ErrorKind::InvalidData),
            }));
        }
    };
    // A write that fails after `to` was opened (out of space on the share) would leave an empty or
    // cut-off mark on the duplicate; it is removed, leaving the mark under `from` as the only one —
    // the state before the fix. A failure to open `to` leaves whatever was there (PR#3434 review).
    write_bytes(to, &body, true)?;
    remove_stream(from)?;
    Ok(true)
}

/// Reads the whole `Zone.Identifier` stream of `path` as bytes, up to [`MAX_CARRIED_MARK`]. A
/// failure is returned as a Win32 code (`None` for a stream over the bound).
fn read_bytes(path: &Path) -> Result<Vec<u8>, Option<u32>> {
    let wide = stream_wide(path);
    // SAFETY: `wide` is NUL-terminated UTF-16 and stays alive during the call.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| win32_error_codes::win32_code(&e))?;
    // SAFETY: A handle returned by the `CreateFileW` just above and held by us alone.
    let handle = unsafe { Owned::new(handle) };

    let mut body = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut read_len: u32 = 0;
        // SAFETY: `handle` is a valid handle opened just before, and `buf` is a valid buffer.
        unsafe { ReadFile(*handle, Some(&mut buf), Some(&mut read_len), None) }
            .map_err(|e| win32_error_codes::win32_code(&e))?;
        if read_len == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buf[..read_len as usize]);
        if body.len() > MAX_CARRIED_MARK {
            return Err(None);
        }
    }
}

/// The Win32 errors that mean "there is nothing to delete". The stream is absent
/// (`FILE_NOT_FOUND`), the `path:stream` form itself is not accepted on non-NTFS (`INVALID_NAME`),
/// and the parent folder itself vanished in the middle of a recursive scan (`PATH_NOT_FOUND`) are
/// all the same for a job: "there was nothing to unblock".
fn is_absent(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_INVALID_NAME.0 || code == ERROR_PATH_NOT_FOUND.0
}

/// Deletes the `Zone.Identifier` stream of `path`. `Ok(true)` if it was deleted, `Ok(false)` if it
/// was not there to begin with ([`is_absent`]). For a read-only file, the attribute is temporarily
/// removed and the deletion is retried (measured).
pub fn remove(path: &Path) -> Result<bool, AppError> {
    // This is a direct write, so it cannot be elevated. Access denied gets a dedicated wording
    // (#2343). A denial that persisted even after removing read-only is mapped here too.
    remove_stream(path).map_err(|e| {
        crate::infrastructure::local_filesystem::write_denied::admin_required_or(e, path)
    })
}

fn remove_stream(path: &Path) -> Result<bool, AppError> {
    let stream = stream_wide(path);
    // SAFETY: `stream` is NUL-terminated UTF-16 and stays alive during the call.
    match unsafe { DeleteFileW(PCWSTR(stream.as_ptr())) } {
        Ok(()) => Ok(true),
        Err(e) => match win32_error_codes::win32_code(&e) {
            Some(code) if is_absent(code) => Ok(false),
            Some(code) if code == ERROR_ACCESS_DENIED.0 => {
                remove_after_clearing_readonly(path, &stream)
            }
            _ => Err(AppError::Io(e.into())),
        },
    }
}

/// The retry when [`remove`] received `ERROR_ACCESS_DENIED`.
///
/// Queries the attributes, and if `FILE_ATTRIBUTE_READONLY` is not set (i.e. the denial is for
/// another reason) returns the original error as it is. If it is set, removes it and retries, and
/// restores the original attributes **regardless of whether the deletion succeeded**.
/// If restoring the attributes itself fails, that is reported in preference to the result of the
/// deletion (to tell the caller that "the attributes may have been left changed").
fn remove_after_clearing_readonly(path: &Path, stream: &[u16]) -> Result<bool, AppError> {
    let attr_wide = win32_path::existing_item_wide(path);
    // SAFETY: `attr_wide` is NUL-terminated UTF-16 and stays alive during the call.
    let original = unsafe { GetFileAttributesW(PCWSTR(attr_wide.as_ptr())) };
    if original == INVALID_FILE_ATTRIBUTES || original & FILE_ATTRIBUTE_READONLY.0 == 0 {
        return Err(AppError::Io(std::io::Error::from_raw_os_error(
            ERROR_ACCESS_DENIED.0 as i32,
        )));
    }

    let cleared = FILE_FLAGS_AND_ATTRIBUTES(original & !FILE_ATTRIBUTE_READONLY.0);
    // SAFETY: Uses the same `attr_wide` as above.
    if let Err(e) = unsafe { SetFileAttributesW(PCWSTR(attr_wide.as_ptr()), cleared) } {
        return Err(AppError::Io(e.into()));
    }

    // SAFETY: `stream` is NUL-terminated UTF-16 built by the caller (`remove`), and stays alive
    // during the call.
    let delete_outcome = match unsafe { DeleteFileW(PCWSTR(stream.as_ptr())) } {
        Ok(()) => Ok(true),
        Err(e) => match win32_error_codes::win32_code(&e) {
            Some(code) if is_absent(code) => Ok(false),
            _ => Err(AppError::Io(e.into())),
        },
    };

    let original_flags = FILE_FLAGS_AND_ATTRIBUTES(original);
    // SAFETY: The same `attr_wide`.
    if let Err(e) = unsafe { SetFileAttributesW(PCWSTR(attr_wide.as_ptr()), original_flags) } {
        return Err(AppError::Io(e.into()));
    }

    delete_outcome
}

/// The resolution backend for `RoleKind::ZoneId` (#1373).
pub struct ZoneIdResolver;

impl RoleResolver for ZoneIdResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        if kind != RoleKind::ZoneId {
            return Ok(RoleValue::ZoneId(None));
        }
        Ok(RoleValue::ZoneId(zone_id_for(item)))
    }
}

/// The Zone.Identifier zone for one item. For the same reason as `sync_status_for` in
/// `sync_status.rs`, virtual paths (whose real entity is not local or has side effects when
/// touched) and `..` ([`FileType::ParentDir`]) are out of scope.
pub fn zone_id_for(item: &RoleItem) -> Option<ZoneId> {
    if item.is_virtual || item.file_type == FileType::ParentDir {
        return None;
    }
    read(&item.path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn write_zone_identifier(path: &Path, body: &str) {
        let stream_path = format!("{}:Zone.Identifier", path.display());
        let mut f = File::create(&stream_path).expect("create Zone.Identifier stream");
        f.write_all(body.as_bytes()).expect("write stream body");
    }

    fn role_item(path: std::path::PathBuf, file_type: FileType, is_virtual: bool) -> RoleItem {
        RoleItem {
            index: 0,
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path,
            file_type,
            is_virtual,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        }
    }

    /// #3389: the mark of an item that still exists is not moved — on NTFS the stream belongs to
    /// the item. Fails if the "item is gone" guard is dropped (the mark would be peeled off a live
    /// file and put on another).
    #[test]
    fn carry_detached_leaves_a_living_items_mark_alone() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.txt");
        let to = dir.path().join("to.txt");
        std::fs::write(&from, b"x").unwrap();
        std::fs::write(&to, b"y").unwrap();
        write_zone_identifier(&from, "[ZoneTransfer]\r\nZoneId=3\r\n");

        assert!(!carry_detached(&from, &to).unwrap());
        assert_eq!(read(&from), Some(ZoneId::Internet));
        assert_eq!(read(&to), None);
    }

    /// PR#3434 review: when the destination mark cannot even be opened for writing, the cleanup of
    /// a partial write must not run — nothing was truncated, and the existing mark is kept. Fails
    /// if the cleanup is tied to every failure of `write_bytes` (the mark would be deleted).
    #[test]
    fn write_bytes_keeps_an_existing_mark_it_could_not_open() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_DELETE: u32 = 0x4;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("to.txt");
        std::fs::write(&path, b"y").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        // A reader that allows deletion but not writing blocks the write-open only.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(format!("{}:Zone.Identifier", path.display()))
            .expect("open the mark for reading");

        assert!(write_bytes(&path, b"[ZoneTransfer]\r\nZoneId=4\r\n", true).is_err());
        drop(reader);
        assert_eq!(read(&path), Some(ZoneId::Internet));
    }

    /// #3389: after an ordinary NTFS rename nothing is left under the old name, so nothing is
    /// written to the new one. Fails if an absent mark is treated as an error or a mark is made up.
    #[test]
    fn carry_detached_does_nothing_when_no_mark_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("gone.txt");
        let to = dir.path().join("to.txt");
        std::fs::write(&to, b"y").unwrap();

        assert!(!carry_detached(&from, &to).unwrap());
        assert_eq!(read(&to), None);
    }

    #[test]
    fn read_returns_none_without_a_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(read(&path), None);
    }

    #[test]
    fn read_parses_an_existing_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(read(&path), Some(ZoneId::Internet));
    }

    /// `read_as_origin` returns `None` (no mark) only when the item exists and the stream does not
    /// (PR#2905 review P2). The item vanishing, a sharing violation and a value that cannot be
    /// interpreted fall to Internet — this fails if an unreadable failure is collapsed to `None` as
    /// `read` does.
    #[test]
    fn read_as_origin_treats_anything_but_a_confirmed_absence_as_internet() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.zip");
        std::fs::write(&plain, b"x").unwrap();
        assert_eq!(read_as_origin(&plain), None);

        assert_eq!(
            read_as_origin(&dir.path().join("moved-away.zip")),
            Some(ZoneId::Internet)
        );

        let marked = dir.path().join("marked.zip");
        std::fs::write(&marked, b"x").unwrap();
        write_zone_identifier(&marked, "[ZoneTransfer]\r\nZoneId=2\r\n");
        assert_eq!(read_as_origin(&marked), Some(ZoneId::Trusted));
        {
            // A stream held with no sharing (cannot be read).
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(format!("{}:Zone.Identifier", marked.display()))
                .unwrap();
            assert_eq!(read_as_origin(&marked), Some(ZoneId::Internet));
        }

        write_zone_identifier(&marked, "[ZoneTransfer]\r\nZoneId=abc\r\n");
        assert_eq!(read_as_origin(&marked), Some(ZoneId::Internet));
    }

    #[test]
    fn write_then_read_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fetched.txt");
        std::fs::write(&path, b"x").unwrap();
        write(&path, ZoneId::Internet).unwrap();
        assert_eq!(read(&path), Some(ZoneId::Internet));
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
    }

    #[test]
    fn write_replaces_an_existing_stream() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fetched.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(
            &path,
            "[ZoneTransfer]\r\nZoneId=2\r\nHostUrl=https://example.com/\r\n",
        );
        write(&path, ZoneId::Internet).unwrap();
        assert_eq!(read(&path), Some(ZoneId::Internet));
        let raw = std::fs::read(format!("{}:Zone.Identifier", path.display())).unwrap();
        assert_eq!(raw, b"[ZoneTransfer]\r\nZoneId=3\r\n");
    }

    #[test]
    fn remove_returns_false_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, b"x").unwrap();
        assert!(!remove(&path).unwrap());
    }

    #[test]
    fn remove_deletes_the_stream_and_keeps_the_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"hello").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");
        let before_modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        assert!(remove(&path).unwrap());

        assert_eq!(read(&path), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        let after_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before_modified, after_modified);
    }

    #[test]
    fn remove_clears_and_restores_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"hello").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");

        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        assert!(remove(&path).unwrap());
        assert_eq!(read(&path), None);
        assert!(
            std::fs::metadata(&path).unwrap().permissions().readonly(),
            "READONLY must still be set after the deletion"
        );

        // Cleanup: let the Drop of TempDir be able to delete the read-only file.
        #[allow(clippy::permissions_set_readonly_false)]
        {
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&path, perms).unwrap();
        }
    }

    #[test]
    fn remove_works_on_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        write_zone_identifier(&sub, "[ZoneTransfer]\r\nZoneId=3\r\n");

        assert_eq!(read(&sub), Some(ZoneId::Internet));
        assert!(remove(&sub).unwrap());
        assert_eq!(read(&sub), None);
    }

    #[test]
    fn zone_id_for_skips_virtual_and_parent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("downloaded.txt");
        std::fs::write(&path, b"x").unwrap();
        write_zone_identifier(&path, "[ZoneTransfer]\r\nZoneId=3\r\n");

        let virtual_item = role_item(path.clone(), FileType::File, true);
        assert_eq!(zone_id_for(&virtual_item), None);

        let parent_item = role_item(path.clone(), FileType::ParentDir, false);
        assert_eq!(zone_id_for(&parent_item), None);

        let normal_item = role_item(path, FileType::File, false);
        assert_eq!(zone_id_for(&normal_item), Some(ZoneId::Internet));
    }
}
