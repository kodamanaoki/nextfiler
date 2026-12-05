//! Changing the NTFS-specific attributes (compression `C` / encryption `E`) (#1464).
//!
//! Passing `FILE_ATTRIBUTE_COMPRESSED` / `FILE_ATTRIBUTE_ENCRYPTED` to `SetFileAttributesW`
//! **returns success and changes nothing** (behavior measured on a real machine, not a documented
//! contract). To actually change them, compression needs `FSCTL_SET_COMPRESSION` and encryption
//! needs `EncryptFileW` / `DecryptFileW`. So "what to do in which order" is split out into the
//! pure function [`plan_steps`], and [`apply`] executes it step by step.
//!
//! - Compression and encryption cannot be set at the same time (a specification that includes
//!   both `C` and `E` is rejected).
//! - A read-only file may not be openable with write access, so when `C` / `E` is changed, `R` is
//!   removed at the start and restored by the final `SetAttrs(new)`.
//! - `EncryptFileW` decompresses a compressed file by itself before encrypting, so no
//!   decompression step is inserted.
//! - A volume that does not support compression (FAT / exFAT / ReFS, a share that does not report
//!   compression, and so on) and encryption on Windows Home fail with
//!   `ERROR_INVALID_FUNCTION`(1) / `ERROR_NOT_SUPPORTED`(50) → [`AppError::Unsupported`].

use crate::domain::error::{AppError, ErrorDetail};
use std::io;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    COMPRESSION_FORMAT_DEFAULT, COMPRESSION_FORMAT_NONE, CreateFileW, DecryptFileW, EncryptFileW,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileAttributesW,
    INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, SetFileAttributesW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
use windows::core::{Owned, PCWSTR};

const COMPRESSED: u32 = FILE_ATTRIBUTE_COMPRESSED.0;
const ENCRYPTED: u32 = FILE_ATTRIBUTE_ENCRYPTED.0;
const READONLY: u32 = FILE_ATTRIBUTE_READONLY.0;
const REPARSE_POINT: u32 = FILE_ATTRIBUTE_REPARSE_POINT.0;

/// `ERROR_INVALID_FUNCTION`. Returned by the FSCTL of a volume that does not support compression.
const ERROR_INVALID_FUNCTION: u32 = 1;
/// `ERROR_NOT_SUPPORTED`. Returned by a SKU / volume that does not support encryption.
const ERROR_NOT_SUPPORTED: u32 = 50;
/// `ERROR_ACCESS_DENIED`. Returned by `DecryptFileW` for an item without a key or on a write
/// denial (#2668).
const ERROR_ACCESS_DENIED: u32 = 5;

/// One step returned by [`plan_steps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// Writes the attributes with `SetFileAttributesW` (the OS ignores the `C` / `E` bits).
    SetAttrs(u32),
    /// `DecryptFileW`.
    Decrypt,
    /// `EncryptFileW`.
    Encrypt,
    /// `FSCTL_SET_COMPRESSION` (`true` to compress, `false` to remove compression).
    Compress(bool),
}

/// Builds the steps to change from the current attributes `cur` to `new` (a pure function).
pub(super) fn plan_steps(cur: u32, new: u32) -> Result<Vec<Step>, AppError> {
    if new & COMPRESSED != 0 && new & ENCRYPTED != 0 {
        return Err(AppError::Io(
            ErrorDetail::key("error-detail-compress-encrypt-exclusive")
                .into_io(io::ErrorKind::InvalidInput),
        ));
    }
    if (cur ^ new) & (COMPRESSED | ENCRYPTED) == 0 {
        return Ok(vec![Step::SetAttrs(new)]);
    }
    // Links (symbolic links / junctions) are rejected. Both `CreateFileW` and `EncryptFileW` open
    // the entity behind the link, which conflicts with the policy of targeting the link itself for
    // attribute and timestamp changes (#1402), and would compress or encrypt an item different
    // from the one shown in the list.
    if cur & REPARSE_POINT != 0 {
        return Err(AppError::Unsupported);
    }

    let mut steps = Vec::new();
    if cur & READONLY != 0 {
        steps.push(Step::SetAttrs(cur & !READONLY));
    }
    let cur_e = cur & ENCRYPTED != 0;
    let new_e = new & ENCRYPTED != 0;
    if cur_e && !new_e {
        steps.push(Step::Decrypt);
    }
    if !new_e && (cur & COMPRESSED) != (new & COMPRESSED) {
        steps.push(Step::Compress(new & COMPRESSED != 0));
    }
    if !cur_e && new_e {
        steps.push(Step::Encrypt);
    }
    steps.push(Step::SetAttrs(new));
    Ok(steps)
}

/// If the Win32 error code means "not supported in this environment", maps it to
/// [`AppError::Unsupported`]; otherwise it wraps `err` as is.
fn map_win32_error(code: u32, err: io::Error) -> AppError {
    match code {
        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => AppError::Unsupported,
        _ => AppError::Io(err),
    }
}

/// Extracts the Win32 error code from a `windows::core::Error`. `Some` only for a FACILITY_WIN32
/// HRESULT (`0x8007xxxx`).
///
/// Up to windows-rs 0.62, `io::Error::from(e).raw_os_error()` returned **the HRESULT itself**, not
/// the Win32 code (for example `ERROR_NOT_SUPPORTED` is `-2147024846` = `0x80070032`), so it did
/// not match 1 / 50 and "not supported" surfaced as a generic I/O error (measured in the in-app
/// verification of #1464). Since 0.101 the conversion unwraps FACILITY_WIN32, but this function
/// keeps reading `e.code()` directly so the classification does not depend on the conversion
/// (and stays correct for other facilities). Reading the lower 16 bits unconditionally would
/// mistake an HRESULT of another facility for a Win32 code.
fn win32_code_of(e: &windows::core::Error) -> Option<u32> {
    const FACILITY_WIN32: u32 = 7;
    let hr = e.code().0 as u32;
    let failure = hr & 0x8000_0000 != 0;
    (failure && (hr >> 16) & 0x1FFF == FACILITY_WIN32).then_some(hr & 0xFFFF)
}

fn map_windows_error(e: windows::core::Error) -> AppError {
    match win32_code_of(&e) {
        Some(code) => map_win32_error(code, e.into()),
        None => AppError::Io(e.into()),
    }
}

/// The mapping of a `DecryptFileW` failure (#2668). An access denial arrives when another user's
/// EFS key is missing, so it becomes a dedicated type rather than the `Io(5)` that would turn into
/// `WriteAccessDenied` (the administrator-rights hint).
fn map_decrypt_error(e: windows::core::Error) -> AppError {
    if win32_code_of(&e) == Some(ERROR_ACCESS_DENIED) {
        AppError::DecryptKeyUnavailable
    } else {
        map_windows_error(e)
    }
}

fn set_compression(path_wide: &[u16], compress: bool) -> Result<(), AppError> {
    // Equivalent to FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES |
    // FILE_WRITE_ATTRIBUTES.
    let access = GENERIC_READ.0 | GENERIC_WRITE.0;
    // SAFETY: `path_wide` is already NUL-terminated and stays alive during the call. The returned
    // handle is handed over with its ownership to `Owned`, so that it is closed exactly once on
    // every route (guide 1.10).
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .map(|handle| Owned::new(handle))
    }
    .map_err(map_windows_error)?;

    let format: u16 = if compress {
        COMPRESSION_FORMAT_DEFAULT.0
    } else {
        COMPRESSION_FORMAT_NONE.0
    };
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            *handle,
            FSCTL_SET_COMPRESSION,
            Some(&format as *const u16 as *const core::ffi::c_void),
            std::mem::size_of::<u16>() as u32,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(map_windows_error)
}

fn run_step(path_wide: &[u16], step: Step) -> Result<(), AppError> {
    let pcw = PCWSTR(path_wide.as_ptr());
    match step {
        Step::SetAttrs(a) => unsafe { SetFileAttributesW(pcw, FILE_FLAGS_AND_ATTRIBUTES(a)) }
            .map_err(|e| AppError::Io(e.into())),
        Step::Decrypt => unsafe { DecryptFileW(pcw, None) }.map_err(map_decrypt_error),
        Step::Encrypt => unsafe { EncryptFileW(pcw) }.map_err(map_windows_error),
        Step::Compress(on) => set_compression(path_wide, on),
    }
}

/// Changes the attributes from `cur` to `new`. If it fails midway, it restores `cur` on a
/// best-effort basis ([`rollback`]) and returns the original error.
pub(super) fn apply(path_wide: &[u16], cur: u32, new: u32) -> Result<(), AppError> {
    let steps = plan_steps(cur, new)?;
    let multi_step = steps.len() > 1;
    for step in steps {
        if let Err(e) = run_step(path_wide, step) {
            if multi_step {
                rollback(path_wide, cur);
            }
            return Err(e);
        }
    }
    // The success of the API alone does not mean C / E changed. For a folder that contains
    // read-only children, `EncryptFileW` **returns success and does not encrypt** (official
    // specification), and `DecryptFileW` has a condition of the same shape. Treating it as success
    // would make the job record it in the history as applied, and the user would think it was
    // encrypted.
    if (cur ^ new) & (COMPRESSED | ENCRYPTED) != 0 {
        let now = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
        if now == INVALID_FILE_ATTRIBUTES || !ntfs_bits_took_effect(now, new) {
            rollback(path_wide, cur);
            return Err(AppError::Unsupported);
        }
    }
    Ok(())
}

/// Whether C / E of the real attributes `now` after applying match the requested `new`.
fn ntfs_bits_took_effect(now: u32, new: u32) -> bool {
    (now ^ new) & (COMPRESSED | ENCRYPTED) == 0
}

/// Restores an item that stopped midway to `cur` (best-effort).
///
/// It restores not only the removed `R` but also **the C / E conversions already done**. The
/// procedure for adding compression to an encrypted item is `Decrypt → Compress`, and on a volume
/// that cannot compress (NTFS with clusters over 4KB, and so on) only the decryption is done
/// before it stops. The job does not count this item among "the ones that could be applied", so it
/// does not go into Undo either, and unless it is restored it **stays in plaintext** while the
/// user sees only a "not supported" notification.
///
/// The restoring steps are not built by inverting the steps already done; instead **the real
/// attributes are read again and [`plan_steps`] builds them** — so even side effects such as
/// `EncryptFileW` silently removing compression need not be held in an inverse table.
fn rollback(path_wide: &[u16], cur: u32) {
    let now = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if now == INVALID_FILE_ATTRIBUTES {
        return;
    }
    let Ok(steps) = plan_steps(now, cur) else {
        return;
    };
    for step in steps {
        if run_step(path_wide, step).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = READONLY;
    const H: u32 = 0x2;
    const A: u32 = 0x20;
    const N: u32 = 0x2000;

    #[test]
    fn plan_compress_readonly_clears_and_restores_r() {
        let steps = plan_steps(R | A, R | A | COMPRESSED).unwrap();
        assert_eq!(
            steps,
            vec![
                Step::SetAttrs(A),
                Step::Compress(true),
                Step::SetAttrs(R | A | COMPRESSED)
            ]
        );
    }

    #[test]
    fn plan_encrypt_from_compressed_skips_fsctl() {
        let steps = plan_steps(COMPRESSED, ENCRYPTED).unwrap();
        assert_eq!(steps, vec![Step::Encrypt, Step::SetAttrs(ENCRYPTED)]);
        assert!(!steps.contains(&Step::Compress(false)));
    }

    #[test]
    fn plan_compress_from_encrypted_decrypts_first() {
        let steps = plan_steps(ENCRYPTED, COMPRESSED).unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Decrypt,
                Step::Compress(true),
                Step::SetAttrs(COMPRESSED)
            ]
        );
    }

    /// The restoration has [`plan_steps`] build "the real attributes at the point it stopped → the
    /// original attributes". An item (with R) where only the decryption was done and compression
    /// stopped it is re-encrypted with R still removed, and R is restored at the end.
    #[test]
    fn rollback_plan_after_decrypt_reencrypts() {
        let cur = R | A | ENCRYPTED;
        // The state where R was removed at the start and the decryption is done.
        let now = A;
        assert_eq!(
            plan_steps(now, cur).unwrap(),
            vec![Step::Encrypt, Step::SetAttrs(cur)]
        );
    }

    /// Even if `EncryptFileW` returns success, it is not reflected unless E is set (a folder that
    /// contains read-only children). Differences in bits other than C / E (such as the A that the
    /// OS adds) are not part of the decision.
    #[test]
    fn ntfs_bits_took_effect_checks_only_c_and_e() {
        let dir = 0x10;
        assert!(
            !ntfs_bits_took_effect(dir, dir | ENCRYPTED),
            "not encrypted, though treated as success"
        );
        assert!(
            !ntfs_bits_took_effect(dir | ENCRYPTED, dir),
            "not decrypted, though treated as success"
        );
        assert!(!ntfs_bits_took_effect(A, A | COMPRESSED));
        assert!(ntfs_bits_took_effect(dir | ENCRYPTED | A, dir | ENCRYPTED));
        assert!(ntfs_bits_took_effect(A | COMPRESSED, COMPRESSED | H));
    }

    #[test]
    fn plan_rejects_both_c_and_e() {
        assert!(plan_steps(0, COMPRESSED | ENCRYPTED).is_err());
    }

    #[test]
    fn plan_rhsa_only_has_no_ntfs_step() {
        let new = R | H | A | N;
        assert_eq!(plan_steps(0, new).unwrap(), vec![Step::SetAttrs(new)]);
        // The case where cur has C and new keeps C as well.
        let new = COMPRESSED | H | N;
        assert_eq!(
            plan_steps(COMPRESSED | A, new).unwrap(),
            vec![Step::SetAttrs(new)]
        );
        // 0 is passed through as is, as a full clear treated as NORMAL.
        assert_eq!(plan_steps(A, 0).unwrap(), vec![Step::SetAttrs(0)]);
    }

    #[test]
    fn plan_rejects_ntfs_change_on_reparse_point() {
        let link = REPARSE_POINT | A;
        assert!(matches!(
            plan_steps(link, link | COMPRESSED),
            Err(AppError::Unsupported)
        ));
        assert!(matches!(
            plan_steps(link, link | ENCRYPTED),
            Err(AppError::Unsupported)
        ));
        // A change that does not touch C / E goes through as usual even for a link.
        assert_eq!(
            plan_steps(link, link | H).unwrap(),
            vec![Step::SetAttrs(link | H)]
        );
    }

    #[test]
    fn map_unsupported_errors() {
        for code in [1u32, 50] {
            let e = map_win32_error(code, io::Error::from_raw_os_error(code as i32));
            assert!(matches!(e, AppError::Unsupported), "code {code}: {e:?}");
        }
        let e = map_win32_error(5, io::Error::from_raw_os_error(5));
        assert!(matches!(e, AppError::Io(ref io) if io.raw_os_error() == Some(5)));
    }

    /// Maps from the form the API actually returns (the HRESULT of `windows::core::Error`). Only
    /// `map_win32_error` had been measured, so a regression that passes an HRESULT as a Win32 code
    /// (shown as "I/O error" on a real machine) was missed.
    #[test]
    fn map_windows_error_from_hresult() {
        use windows::core::{Error, HRESULT};
        let err = |hr: u32| Error::from(HRESULT(hr as i32));
        // HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED / ERROR_INVALID_FUNCTION).
        for hr in [0x8007_0032u32, 0x8007_0001] {
            assert!(
                matches!(map_windows_error(err(hr)), AppError::Unsupported),
                "{hr:#x}"
            );
        }
        // HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED) stays Io.
        assert!(matches!(
            map_windows_error(err(0x8007_0005)),
            AppError::Io(_)
        ));
        // One of another facility whose lower 16 bits are 50 (FACILITY_ITF) is not regarded as a
        // Win32 code.
        assert!(matches!(
            map_windows_error(err(0x8004_0032)),
            AppError::Io(_)
        ));
    }

    /// Only an access denial in decryption becomes the dedicated type (#2668). Everything else
    /// keeps the ordinary mapping.
    #[test]
    fn map_decrypt_error_separates_access_denied() {
        use windows::core::{Error, HRESULT};
        let err = |hr: u32| Error::from(HRESULT(hr as i32));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0005)),
            AppError::DecryptKeyUnavailable
        ));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0032)),
            AppError::Unsupported
        ));
        assert!(matches!(
            map_decrypt_error(err(0x8007_0020)),
            AppError::Io(_)
        ));
    }
}
