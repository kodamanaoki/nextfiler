use crate::domain::error::{AppError, ErrorDetail};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    CONNECT_TEMPORARY, NET_CONNECT_FLAGS, NETRESOURCEW, RESOURCETYPE_DISK, WNetAddConnection2W,
    WNetCancelConnection2W,
};
use windows::core::PCWSTR;

static CONNECTED_SHARES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn connected_shares() -> &'static Mutex<HashSet<String>> {
    CONNECTED_SHARES.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Establishes a connection to a UNC path (`\\server\share` form).
///
/// An argument that is `None` is passed to `WNetAddConnection2W` as NULL. NULL is not anonymous
/// (the Win32 contract):
/// - `username` is NULL → the default user name (the user context of this process)
/// - `password` is NULL → the current default password of that user
/// - `password` is an empty string → no password is used
///
/// Source:
/// <https://learn.microsoft.com/en-us/windows/win32/api/winnetwk/nf-winnetwk-wnetaddconnection2w>
pub(super) fn connect_share(
    unc_path: &str,
    username: Option<&str>,
    password: Option<&str>,
    domain: Option<&str>,
) -> Result<(), AppError> {
    let mut remote_wide: Vec<u16> = unc_path.encode_utf16().chain(std::iter::once(0)).collect();

    let user_str = match (domain, username) {
        (Some(d), Some(u)) => Some(format!("{}\\{}", d, u)),
        (None, Some(u)) => Some(u.to_string()),
        _ => None,
    };
    let user_wide: Option<Vec<u16>> = user_str
        .as_deref()
        .map(|s| s.encode_utf16().chain(std::iter::once(0)).collect());
    let pass_wide: Option<Vec<u16>> =
        password.map(|s| s.encode_utf16().chain(std::iter::once(0)).collect());

    let net_resource = NETRESOURCEW {
        dwScope: Default::default(),
        dwType: RESOURCETYPE_DISK,
        dwDisplayType: 0,
        dwUsage: 0,
        lpLocalName: windows::core::PWSTR::null(),
        lpRemoteName: windows::core::PWSTR::from_raw(remote_wide.as_mut_ptr()),
        lpComment: windows::core::PWSTR::null(),
        lpProvider: windows::core::PWSTR::null(),
    };

    let result = unsafe {
        let username_pcwstr = user_wide
            .as_ref()
            .map(|w| PCWSTR(w.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let password_pcwstr = pass_wide
            .as_ref()
            .map(|w| PCWSTR(w.as_ptr()))
            .unwrap_or(PCWSTR::null());

        WNetAddConnection2W(
            &net_resource,
            password_pcwstr,
            username_pcwstr,
            CONNECT_TEMPORARY,
        )
    };

    if result != NO_ERROR {
        return Err(map_wnet_error(result, unc_path));
    }

    if let Ok(mut shares) = connected_shares().lock() {
        shares.insert(unc_path.to_string());
    }

    Ok(())
}

/// Drops the connection to a UNC path.
pub(super) fn disconnect_share(unc_path: &str) -> Result<(), AppError> {
    let wide: Vec<u16> = unc_path.encode_utf16().chain(std::iter::once(0)).collect();

    let result =
        unsafe { WNetCancelConnection2W(PCWSTR(wide.as_ptr()), NET_CONNECT_FLAGS(0), true) };

    if result != NO_ERROR {
        return Err(map_wnet_error(result, unc_path));
    }

    if let Ok(mut shares) = connected_shares().lock() {
        shares.remove(unc_path);
    }

    Ok(())
}

/// Returns whether the given UNC path is already connected (refers only to the internal state).
pub(super) fn is_share_connected(unc_path: &str) -> bool {
    connected_shares()
        .lock()
        .map(|shares| shares.contains(unc_path))
        .unwrap_or(false)
}

/// A detail message that plugs the destination UNC into `{$path}`. **It is not resolved here**
/// (#1652) — if the language is switched before display, only the outer `error-smb-connection`
/// turns into the new language and the two get mixed.
fn detail(key: &'static str, unc_path: &str) -> ErrorDetail {
    ErrorDetail::key_with(key, vec![("path", unc_path.to_string())])
}

pub(crate) fn map_wnet_error(error: WIN32_ERROR, context: &str) -> AppError {
    match error.0 {
        // ERROR_ACCESS_DENIED
        5 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-access-denied", context),
            win32_code: Some(5),
        },
        // ERROR_GEN_FAILURE. After a failure (1244) without credentials against the NAS of the
        // development machine, for a little under a minute an attempt without credentials against
        // the same server name was answered with this at once, without going to the server (the
        // same even if the share name differed. A host name and an IP are counted separately, and
        // an attempt with credentials did reach the server, #2497). It is a generic failure, so it
        // can be returned for other causes too, but "Win32=31" of `error-detail-smb-other` tells
        // the user nothing, so the detail message states the observed cause and the remedy.
        31 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-gen-failure", context),
            win32_code: Some(31),
        },
        // ERROR_BAD_NETPATH
        53 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-server-unreachable", context),
            win32_code: Some(53),
        },
        // ERROR_NETNAME_DELETED
        64 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-session-disconnected", context),
            win32_code: Some(64),
        },
        // ERROR_BAD_NET_NAME
        67 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-share-not-found", context),
            win32_code: Some(67),
        },
        // ERROR_SEM_TIMEOUT
        121 => AppError::SmbTimeout {
            server: context.to_string(),
        },
        // ERROR_LOGON_FAILURE / ERROR_INVALID_PASSWORD. A wrong password can come back as 86 (86
        // was measured for `\\localhost\C$` with a nonexistent user and a wrong password, #2480).
        // If it is not treated as an authentication failure, the re-entry dialog does not appear
        // and it ends with only the error text.
        86 | 1326 => AppError::SmbAuthError {
            server: context.to_string(),
        },
        // ERROR_NETWORK_UNREACHABLE
        1231 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-network-unreachable", context),
            win32_code: Some(1231),
        },
        // ERROR_NOT_AUTHENTICATED. When connecting without credentials to a nonexistent share, the
        // NAS of the development machine returned this instead of 67 (an existing share passed
        // without credentials, and with a fictitious user 86 was returned first, #2491). The value
        // when connecting to a nonexistent share with credentials, and the value when connecting
        // without credentials to an existing share on a configuration that does not allow guest
        // connections, have not been measured. The observed meaning is a mistake in the share name,
        // so, as with 67, it is not mapped to `SmbAuthError` (it is not sent to the re-entry dialog
        // of [Reconnect]).
        1244 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-not-authenticated", context),
            win32_code: Some(1244),
        },
        code => AppError::SmbConnectionError {
            // `code` is passed as a string. Passed as a number, it goes through Fluent's number
            // formatting, and the moment that changes to an implementation that inserts digit
            // separators, the error code turns into something like `2,147,943,568` (it was measured
            // that the current fluent-bundle does not insert them).
            message: ErrorDetail::key_with(
                "error-detail-smb-other",
                vec![("code", code.to_string()), ("path", context.to_string())],
            ),
            win32_code: Some(code),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smb_error_mapping_access_denied() {
        let err = map_wnet_error(WIN32_ERROR(5), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(5),
                ..
            }
        ));
    }

    #[test]
    fn test_smb_error_mapping_bad_netpath() {
        let err = map_wnet_error(WIN32_ERROR(53), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(53),
                ..
            }
        ));
    }

    #[test]
    fn test_smb_error_mapping_netname_deleted() {
        let err = map_wnet_error(WIN32_ERROR(64), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(64),
                ..
            }
        ));
    }

    #[test]
    fn test_smb_error_mapping_bad_net_name() {
        let err = map_wnet_error(WIN32_ERROR(67), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(67),
                ..
            }
        ));
    }

    #[test]
    fn test_smb_error_mapping_timeout() {
        let err = map_wnet_error(WIN32_ERROR(121), r"\\server\share");
        assert!(matches!(err, AppError::SmbTimeout { .. }));
    }

    #[test]
    fn test_smb_auth_failure() {
        // ERROR_LOGON_FAILURE (1326) → SmbAuthError
        let err = map_wnet_error(WIN32_ERROR(1326), r"\\server\share");
        assert!(matches!(err, AppError::SmbAuthError { .. }));
    }

    #[test]
    fn test_smb_invalid_password_is_auth_failure() {
        // ERROR_INVALID_PASSWORD (86) → SmbAuthError (the measured value for a wrong password,
        // #2480)
        let err = map_wnet_error(WIN32_ERROR(86), r"\\server\share");
        assert!(matches!(err, AppError::SmbAuthError { .. }));
    }

    #[test]
    fn test_smb_error_mapping_gen_failure() {
        // ERROR_GEN_FAILURE (31) gets a detail message that conveys the remnant of the immediately
        // preceding failure, not the generic "Win32=31" (#2497)
        let err = map_wnet_error(WIN32_ERROR(31), r"\\server\share");
        match err {
            AppError::SmbConnectionError {
                message,
                win32_code: Some(31),
            } => assert_eq!(
                message,
                ErrorDetail::key_with(
                    "error-detail-smb-gen-failure",
                    vec![("path", r"\\server\share".to_string())]
                )
            ),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn test_smb_error_mapping_not_authenticated() {
        // ERROR_NOT_AUTHENTICATED (1244) is not mapped to an authentication failure, and gets a
        // dedicated detail message (#2491)
        let err = map_wnet_error(WIN32_ERROR(1244), r"\\server\share");
        match err {
            AppError::SmbConnectionError {
                message,
                win32_code: Some(1244),
            } => assert_eq!(
                message,
                ErrorDetail::key_with(
                    "error-detail-smb-not-authenticated",
                    vec![("path", r"\\server\share".to_string())]
                )
            ),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn test_smb_error_mapping_network_unreachable() {
        let err = map_wnet_error(WIN32_ERROR(1231), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(1231),
                ..
            }
        ));
    }

    #[test]
    fn test_smb_error_mapping_unknown_code() {
        let err = map_wnet_error(WIN32_ERROR(9999), r"\\server\share");
        assert!(matches!(
            err,
            AppError::SmbConnectionError {
                win32_code: Some(9999),
                ..
            }
        ));
    }
}
