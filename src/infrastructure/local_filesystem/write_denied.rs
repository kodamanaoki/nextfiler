//! Maps an access denial raised at a write site to the dedicated
//! [`AppError::WriteAccessDenied`] (#2343).
//!
//! The merge point is the "write site" because mapping uniformly downstream, as `message_key` /
//! `handle_error` / `FailureDetail` do, would also show the elevation hint for the `Io(5)` of
//! reads (listing, `open_read`, hashing), which could not be told apart from a read denial.
//! Downstream also cannot tell whether the destination is local (a network location is not fixed
//! by elevation, so it is excluded from the dedicated wording).

use crate::domain::error::AppError;
use std::path::Path;

/// Whether `AppError::Io` is an access denial (Win32 5, or its HRESULT form `0x80070005`).
pub(crate) fn is_access_denied(e: &AppError) -> bool {
    const ERROR_ACCESS_DENIED: u32 = 5;
    const E_ACCESSDENIED: u32 = 0x8007_0005;
    matches!(
        e,
        AppError::Io(io) if io
            .raw_os_error()
            .is_some_and(|c| c as u32 == ERROR_ACCESS_DENIED || c as u32 == E_ACCESSDENIED)
    )
}

/// Maps a failure `e` to create a temporary file next to `path` with `tempfile`, by the same rule
/// as [`admin_required_or`] (#2710).
///
/// `tempfile` wraps the os error in its own `PathError` and returns it, so the outer
/// `raw_os_error()` is `None` and the inside cannot be reached from outside (`PathError::source`
/// returns the source of the inner `io::Error`, not the `io::Error` itself; tempfile 3.27
/// `error.rs`). Only the kind remains, so the decision is made on the kind. The only os errors
/// that the Windows std folds into `PermissionDenied` are `ERROR_ACCESS_DENIED` and `WSAEACCES`,
/// and creating a file can return only the former.
pub(crate) fn temp_file_denied_or(e: std::io::Error, path: &Path) -> AppError {
    temp_file_classify(
        e,
        path,
        crate::infrastructure::network_path::is_network_path,
    )
}

/// The decision body of [`temp_file_denied_or`] (the network check is a parameter for the same
/// reason as in [`classify`]).
fn temp_file_classify(
    e: std::io::Error,
    path: &Path,
    is_network: impl Fn(&Path) -> bool,
) -> AppError {
    if e.raw_os_error().is_none() && e.kind() == std::io::ErrorKind::PermissionDenied {
        if is_network(path) {
            AppError::Io(e)
        } else {
            AppError::WriteAccessDenied(path.display().to_string())
        }
    } else {
        classify(AppError::Io(e), path, is_network)
    }
}

/// Turns `e` raised by a write into [`AppError::WriteAccessDenied`] if it is an access denial at
/// the local `path`. Anything else (other errors, a network location) is returned as is. Call it
/// only at a write site.
pub(crate) fn admin_required_or(e: AppError, path: &Path) -> AppError {
    classify(
        e,
        path,
        crate::infrastructure::network_path::is_network_path,
    )
}

/// The decision body of [`admin_required_or`]. The network check is a parameter because CI has no
/// network drive, so with the real check the tests would stay green even if the guard
/// (`!is_network`) were removed (the same shape as `network_path::classify`). `is_network` is
/// called only on a denial (short-circuit).
fn classify(e: AppError, path: &Path, is_network: impl Fn(&Path) -> bool) -> AppError {
    if is_access_denied(&e) && !is_network(path) {
        AppError::WriteAccessDenied(path.display().to_string())
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io(code: i32) -> AppError {
        AppError::Io(std::io::Error::from_raw_os_error(code))
    }

    fn never_called(_: &Path) -> bool {
        panic!("is_network must not be called");
    }

    /// Only an **access denial** redoes the finishing of a copy through the shell (#1450, the user
    /// in `transfer.rs`). If `AlreadyExists` were routed there too, the shell's rename could show
    /// an overwrite confirmation and replace an existing item.
    #[test]
    fn is_access_denied_matches_only_access_denied() {
        assert!(is_access_denied(&io(5)));
        assert!(is_access_denied(&io(0x8007_0005_u32 as i32)));
        assert!(!is_access_denied(&AppError::AlreadyExists("a".into())));
        assert!(!is_access_denied(&io(32))); // ERROR_SHARING_VIOLATION
    }

    /// The failure of the real `NamedTempFile::new_in` has no os error on the outside (pins the
    /// premise; #2710). If it ever does, the kind-based decision of `temp_file_denied_or` is no
    /// longer needed.
    #[test]
    fn a_real_tempfile_error_hides_its_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let e = tempfile::NamedTempFile::new_in(dir.path().join("missing")).unwrap_err();
        assert_eq!(e.raw_os_error(), None);
        assert!(
            !is_access_denied(&AppError::Io(e)),
            "the outer error alone is not mapped"
        );
    }

    /// A wrapped `PermissionDenied` that lost its os error is mapped when local and not mapped
    /// when on the network.
    #[test]
    fn a_wrapped_permission_denied_from_tempfile_is_converted() {
        let wrapped = || {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                std::io::Error::other("stand-in for PathError"),
            )
        };
        let r = temp_file_classify(wrapped(), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(p) if p == r"C:\x"));
        let r = temp_file_classify(wrapped(), Path::new(r"\\nas\share\x"), |_| true);
        assert!(matches!(r, AppError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied));
    }

    /// Other kinds, and failures that carry an os error, follow the existing rule (decided by the
    /// code).
    #[test]
    fn temp_file_classify_keeps_the_code_rule_for_other_errors() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "x");
        let r = temp_file_classify(not_found, Path::new(r"C:\x"), never_called);
        assert!(matches!(r, AppError::Io(_)));
        let r = temp_file_classify(
            std::io::Error::from_raw_os_error(5),
            Path::new(r"C:\x"),
            |_| false,
        );
        assert!(matches!(r, AppError::WriteAccessDenied(_)));
        let r = temp_file_classify(
            std::io::Error::from_raw_os_error(32),
            Path::new(r"C:\x"),
            never_called,
        );
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(32)));
    }

    #[test]
    fn win32_access_denied_is_converted() {
        let r = classify(io(5), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(p) if p == r"C:\x"));
    }

    #[test]
    fn hresult_access_denied_is_converted() {
        let r = classify(io(0x8007_0005_u32 as i32), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::WriteAccessDenied(_)));
    }

    #[test]
    fn other_io_codes_pass_through() {
        let r = classify(io(2), Path::new(r"C:\x"), |_| false);
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(2)));
    }

    #[test]
    fn network_location_passes_through() {
        let r = classify(io(5), Path::new(r"\\nas\share\x"), |_| true);
        assert!(matches!(r, AppError::Io(e) if e.raw_os_error() == Some(5)));
    }

    #[test]
    fn non_io_errors_pass_through() {
        let r = classify(
            AppError::PathNotFound("a".into()),
            Path::new(r"C:\x"),
            |_| false,
        );
        assert!(matches!(r, AppError::PathNotFound(_)));
    }

    #[test]
    fn network_check_is_skipped_when_not_denied() {
        let r = classify(io(2), Path::new(r"C:\x"), never_called);
        assert!(matches!(r, AppError::Io(_)));
        let r = classify(
            AppError::PathNotFound("a".into()),
            Path::new(r"C:\x"),
            never_called,
        );
        assert!(matches!(r, AppError::PathNotFound(_)));
    }
}
