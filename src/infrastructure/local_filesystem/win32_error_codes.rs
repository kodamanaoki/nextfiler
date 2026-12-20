/// SEVERITY_ERROR | FACILITY_ITF — shell operation canceled
pub const HRESULT_SHELL_CANCELLED: u32 = 0x80270000;
/// ERROR_CANCELLED wrapped in an HRESULT
pub const HRESULT_USER_CANCELLED: u32 = 0x800704C7;

/// The `COPYENGINE_E_*` values carried by the Post event of `IFileOperationProgressSink` that
/// indicate the source and the destination of a sharing violation or an access denial (#1348).
/// Both [`crate::infrastructure::restart_manager`] and
/// [`crate::infrastructure::local_filesystem::transfer`] use them with the same meaning, so they
/// are placed in exactly one place here (if duplicated, fixing only one copy would leave the check
/// green).
pub const COPYENGINE_E_SHARING_VIOLATION_SRC: u32 = 0x8027_0027;
pub const COPYENGINE_E_SHARING_VIOLATION_DEST: u32 = 0x8027_0028;
pub const COPYENGINE_E_ACCESS_DENIED_SRC: u32 = 0x8027_0021;
pub const COPYENGINE_E_ACCESS_DENIED_DEST: u32 = 0x8027_0022;

/// A folder was to be carried where the destination has a **file** of the same name (#3409).
pub const COPYENGINE_E_FLD_IS_FILE_DEST: u32 = 0x8027_000B;
/// A file was to be carried where the destination has a **folder** of the same name (#3409).
pub const COPYENGINE_E_FILE_IS_FLD_DEST: u32 = 0x8027_000C;
/// A file does not fit the destination's file system, e.g. 4 GiB + 1 byte onto FAT32 (#3375).
/// Measured: without confirmation (`FOF_NOERRORUI`) the list showed only this number.
pub const COPYENGINE_E_FILE_TOO_LARGE: u32 = 0x8027_000D;

/// Whether `hr` is in the number range of the shell's copy engine (`COPYENGINE_S_*` /
/// `COPYENGINE_E_*`, facility `0x27`).
///
/// **Windows has no text for these numbers, but another component shares the range** (#3409):
/// asked for `0x8027000B`, Windows answers with a message about "SoH packets", and for `0x8027000C`
/// one about the "NapAgent service" (measured on Japanese Windows 11). A text obtained for a number
/// in this range is never about the copy.
pub fn is_copy_engine_code(hr: u32) -> bool {
    (hr >> 16) & 0x1FFF == 0x27
}

/// Decides whether the HRESULT indicates a cancel operation by the user
pub fn is_cancelled(code: u32) -> bool {
    code == HRESULT_SHELL_CANCELLED || code == HRESULT_USER_CANCELLED
}

/// The outcome of an item that one Post event of `IFileOperationProgressSink` tells (#1904).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostItemVerdict {
    /// It reached the destination.
    Transferred,
    /// **It did not arrive, but it is not a failure** — the shell skipped it according to policy
    /// (`COPYENGINE_S_*`).
    Skipped,
    /// It failed.
    Failed,
    /// Not decided yet. This is `COPYENGINE_S_PENDING` (for example while an error UI is shown),
    /// and **another event follows for the same item** (measurement; `transfer_outcome_probe`).
    Pending,
}

/// `COPYENGINE_S_PENDING`. It is a **success code, yet nothing has finished**, so it is looked at
/// separately.
const COPYENGINE_S_PENDING: u32 = 0x0027_000B;

/// Decides the outcome of an item from the `(hr, whether an actual destination came with it)` of
/// a Post event (#1904).
///
/// # Why it is not checked against a table of constants
///
/// There are 13 `COPYENGINE_S_*` and 77 `COPYENGINE_E_*` (the number of definitions in `windows`
/// 0.62.2). Enumerating them and matching **silently misclassifies the day a code that is not in
/// the table arrives** — if a new spelling of a skip falls to the "transferred" side, an item
/// that was not transferred disappears from the list. Two inputs are enough to decide:
///
/// - **Severity**: if `hr` is a failure, it is a failure.
/// - **Whether there is an actual destination**: even if `hr` is a success, if
///   `psinewlycreated` does not arrive, nothing exists at the destination.
///
/// Measurement (`transfer_outcome_probe`; Japanese Windows 11):
///
/// | Event | `hr` | Constant name | Actual destination |
/// | --- | --- | --- | --- |
/// | Success | `0x00000000` | `S_OK` | Yes |
/// | The existing file is newer with `FOFX_KEEPNEWERFILE` | `0x00270005` | `COPYENGINE_S_USER_IGNORED` | None |
/// | The destination is exclusively locked | `0x80270028` | `COPYENGINE_E_SHARING_VIOLATION_DEST` | None |
/// | An error UI is shown | `0x0027000B` | `COPYENGINE_S_PENDING` | None |
///
/// **A cancel is returned as a failure.** So that the caller can treat it separately with
/// [`is_cancelled`], this function says only that "it did not arrive".
pub fn classify_post_item(hr: u32, has_dest: bool) -> PostItemVerdict {
    if hr == COPYENGINE_S_PENDING {
        return PostItemVerdict::Pending;
    }
    // The severity bit. If the top bit of the `HRESULT` is set, it is a failure.
    if hr & 0x8000_0000 != 0 {
        return PostItemVerdict::Failed;
    }
    if has_dest {
        PostItemVerdict::Transferred
    } else {
        PostItemVerdict::Skipped
    }
}

/// Whether the `hr` of a Post event says that a transferred item was carried in one piece, so that
/// nothing below it gets an event of its own (#3446).
///
/// Measured for a move (`probe_move_merge_events`; Japanese Windows 11, within a volume and to
/// another one): a folder that the destination does not have, and every file, arrive with
/// `COPYENGINE_S_DONT_PROCESS_CHILDREN`. A folder that merges into an existing one, or that is made
/// again on another volume, arrives with `COPYENGINE_S_NOT_HANDLED` or `COPYENGINE_S_MERGE`, and what
/// is below it is reported item by item.
///
/// The codes are not a contract. Any other one is taken for "reported item by item": then a tag is not
/// moved along, but none is put on an unrelated file.
pub fn carried_in_one_piece(hr: u32) -> bool {
    hr == windows::Win32::UI::Shell::COPYENGINE_S_DONT_PROCESS_CHILDREN.0 as u32
}

/// Extracts the Win32 error code (the equivalent of `GetLastError`) from a
/// [`windows::core::Error`]. Returns [`None`] unless it has the `HRESULT_FROM_WIN32` form
/// (`0x8007xxxx`).
///
/// **What `Error::code()` returns is an HRESULT, not a Win32 error code.** An API failure in
/// windows-rs goes through `Error::from_win32`, i.e. `HRESULT_FROM_WIN32(GetLastError())`, so
/// [`ERROR_PATH_NOT_FOUND`](windows::Win32::Foundation::ERROR_PATH_NOT_FOUND) arrives as
/// `0x80070003`, not `3`. Comparing `code().0 as u32` with `3` is **forever false**, and the
/// whole branch stays dead while the check still passes (#1673; the raw HRESULT appeared in the
/// user's modal as `os error -2147024893`).
///
/// The extraction is consolidated into this one function because if the same decision were split
/// across several places, **fixing only one would leave the check green**. It takes a
/// [`windows::core::Error`], so there is no room left for a caller to compare the HRESULT raw.
pub fn win32_code(error: &windows::core::Error) -> Option<u32> {
    let hresult = error.code().0 as u32;
    if hresult & 0xFFFF_0000 == 0x8007_0000 {
        Some(hresult & 0xFFFF)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    };
    use windows::core::HRESULT;

    /// Builds an error from a `u32` HRESULT. `HRESULT` is an `i32`, so this is to bring the look
    /// of the test side close to the actual value (`0x80070003`).
    fn error_from(hresult: u32) -> windows::core::Error {
        windows::core::Error::from_hresult(HRESULT(hresult as i32))
    }

    /// Pins the `windows::core::Error` -> `std::io::Error` conversion so that a future windows-rs
    /// update that changes it again is noticed. Up to windows-rs 0.62 the conversion kept the
    /// HRESULT (`from_raw_os_error(hresult)`); since 0.101 an HRESULT of FACILITY_WIN32 is
    /// unwrapped to the Win32 code and other HRESULTs keep the full value.
    /// `write_denied::is_access_denied` accepts both forms, so it is not affected either way.
    #[test]
    fn windows_error_converts_to_the_win32_io_error() {
        let denied = std::io::Error::from(error_from(0x8007_0005));
        assert_eq!(denied.raw_os_error(), Some(5));
        assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);

        let failed = std::io::Error::from(error_from(0x8000_4005));
        assert_eq!(failed.raw_os_error(), Some(0x8000_4005_u32 as i32));
    }

    #[test]
    fn test_is_cancelled_shell_cancelled() {
        assert!(is_cancelled(HRESULT_SHELL_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_user_cancelled() {
        assert!(is_cancelled(HRESULT_USER_CANCELLED));
    }

    #[test]
    fn test_is_cancelled_returns_false_for_other_codes() {
        assert!(!is_cancelled(0x00000000)); // S_OK
        assert!(!is_cancelled(0x80004005)); // E_FAIL
        assert!(!is_cancelled(0x80070005)); // E_ACCESSDENIED
    }

    /// The lower code can be taken from a Win32 error wrapped in an HRESULT.
    #[test]
    fn win32_code_unwraps_hresult_from_win32() {
        assert_eq!(
            win32_code(&error_from(0x80070003)),
            Some(ERROR_PATH_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070002)),
            Some(ERROR_FILE_NOT_FOUND.0)
        );
        assert_eq!(
            win32_code(&error_from(0x80070005)),
            Some(ERROR_ACCESS_DENIED.0)
        );
    }

    /// **A raw Win32 error code passed as an HRESULT does not match.** This non-match is exactly
    /// the hole of #1673; the side that wrote `err_code == 3` was dead the other way around,
    /// "`0x80070003` does not match". Unless both directions are measured, a mutation that
    /// reverts either direction passes green.
    #[test]
    fn win32_code_rejects_bare_win32_codes() {
        assert_eq!(win32_code(&error_from(ERROR_PATH_NOT_FOUND.0)), None);
        assert_eq!(win32_code(&error_from(ERROR_FILE_NOT_FOUND.0)), None);
    }

    /// An HRESULT other than FACILITY_WIN32 has no Win32 code. If `0x80270000` (the shell cancel
    /// of FACILITY_ITF) were treated as `0x0000`, the cancel would turn into `ERROR_SUCCESS`.
    #[test]
    fn win32_code_is_none_for_other_facilities() {
        assert_eq!(win32_code(&error_from(0x80004005)), None); // E_FAIL
        assert_eq!(win32_code(&error_from(HRESULT_SHELL_CANCELLED)), None);
    }

    // ─── Outcome of a Post event (#1904) ─────────────────────────────────

    /// Pins the 4 measured combinations as they are. **The values were taken on a real machine
    /// by `transfer_outcome_probe`**, and the names were fixed by matching them against the
    /// constant table of `windows` 0.62.2.
    #[test]
    fn classify_post_item_matches_the_measured_codes() {
        // Success (S_OK + an actual destination).
        assert_eq!(
            classify_post_item(0x0000_0000, true),
            PostItemVerdict::Transferred
        );
        // COPYENGINE_S_USER_IGNORED. An item whose existing file was newer under
        // FOFX_KEEPNEWERFILE.
        assert_eq!(
            classify_post_item(0x0027_0005, false),
            PostItemVerdict::Skipped
        );
        // COPYENGINE_E_SHARING_VIOLATION_DEST. An item whose destination was exclusively locked.
        assert_eq!(
            classify_post_item(0x8027_0028, false),
            PostItemVerdict::Failed
        );
        // COPYENGINE_S_PENDING. An error UI is shown and nothing is decided yet.
        assert_eq!(
            classify_post_item(0x0027_000B, false),
            PostItemVerdict::Pending
        );
    }

    /// **Even a success code means "not transferred" if there is no actual destination.** This
    /// is the existing hole where the decision used only `hr.is_err()`: the skip of
    /// `COPYENGINE_S_USER_IGNORED` (a success code) fell to the "transferred" side and vanished
    /// from the list entirely.
    #[test]
    fn a_success_code_without_a_destination_is_not_a_transfer() {
        for hr in [
            0x0000_0000, // S_OK
            0x0027_0001, // COPYENGINE_S_YES
            0x0027_0003, // COPYENGINE_S_NOT_HANDLED
            0x0027_0005, // COPYENGINE_S_USER_IGNORED
            0x0027_000A, // COPYENGINE_S_ALREADY_DONE
        ] {
            assert_eq!(
                classify_post_item(hr, false),
                PostItemVerdict::Skipped,
                "the success code 0x{hr:08X} without an actual destination must be a skip"
            );
        }
    }

    /// **A failure does not waver on whether there is an actual destination.** If a mutation
    /// branches the failure side on `has_dest`, an item that is an error yet came with a
    /// destination (a partially written file) turns into "transferred".
    #[test]
    fn a_failure_stays_a_failure_even_with_a_destination() {
        for hr in [
            0x8027_0000_u32, // COPYENGINE_E_USER_CANCELLED
            0x8027_0021,     // COPYENGINE_E_ACCESS_DENIED_SRC
            0x8027_0028,     // COPYENGINE_E_SHARING_VIOLATION_DEST
            0x8000_4005,     // E_FAIL (a failure other than COPYENGINE is treated the same)
        ] {
            assert_eq!(classify_post_item(hr, true), PostItemVerdict::Failed);
            assert_eq!(classify_post_item(hr, false), PostItemVerdict::Failed);
        }
    }

    /// If `COPYENGINE_S_PENDING` were treated as a plain success code, **the pending event would
    /// settle the item** — it would be listed as a "skip" without ever seeing the real outcome
    /// that follows for the same item (in the measurement, `COPYENGINE_E_USER_CANCELLED` came
    /// after it). It is pending regardless of whether there is an actual destination.
    #[test]
    fn pending_is_not_folded_into_skipped() {
        assert_eq!(
            classify_post_item(COPYENGINE_S_PENDING, false),
            PostItemVerdict::Pending
        );
        assert_eq!(
            classify_post_item(COPYENGINE_S_PENDING, true),
            PostItemVerdict::Pending
        );
    }
}
