use crate::domain::error::AppError;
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

/// UNCパス（\\server\share 形式）への接続を確立する。
/// credential が None の場合は匿名接続を試みる。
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

/// UNCパスへの接続を切断する。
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

/// 指定した UNCパスが接続済みかどうかを返す（内部状態のみ参照）。
pub(super) fn is_share_connected(unc_path: &str) -> bool {
    connected_shares()
        .lock()
        .map(|shares| shares.contains(unc_path))
        .unwrap_or(false)
}

fn map_wnet_error(error: WIN32_ERROR, context: &str) -> AppError {
    match error.0 {
        // ERROR_ACCESS_DENIED
        5 => AppError::PermissionDenied(format!("Access denied: {}", context)),
        // ERROR_LOGON_FAILURE
        1326 => AppError::AuthenticationError(format!(
            "Logon failure (invalid credentials): {}",
            context
        )),
        // ERROR_BAD_NETPATH
        53 => AppError::PathNotFound(format!("Network path not found: {}", context)),
        // ERROR_NETWORK_UNREACHABLE
        1231 => AppError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("Network unreachable: {}", context),
        )),
        code => AppError::Io(std::io::Error::from_raw_os_error(code as i32)),
    }
}
