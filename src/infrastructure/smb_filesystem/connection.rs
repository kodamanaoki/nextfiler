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

/// UNCパス（\\server\share 形式）への接続を確立する。
///
/// `None` の引数は NULL のまま `WNetAddConnection2W` へ渡す。NULL は匿名ではない（Win32 の契約）:
/// - `username` が NULL → 既定のユーザー名（このプロセスのユーザーコンテキスト）
/// - `password` が NULL → そのユーザーの現在の既定パスワード（資格情報マネージャーの保存分を含む）
/// - `password` が空文字列 → パスワードを使わない
///
/// 出典: <https://learn.microsoft.com/en-us/windows/win32/api/winnetwk/nf-winnetwk-wnetaddconnection2w>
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

/// `{$path}` に接続先 UNC を差し込む詳細文。**ここでは解決しない**（#1652）——表示までの間に
/// 言語が切り替わると、外側の `error-smb-connection` だけが新しい言語になって混在する。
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
        // ERROR_GEN_FAILURE。開発機の NAS へ資格情報なしで失敗（1244）したあと、1 分足らずのあいだ
        // 同じサーバー名への資格情報なしの試行は、サーバーへ行かずにこれが即答された（共有名が
        // 違っても同じ。ホスト名と IP は別に数えられ、資格情報付きの試行はサーバーまで届いた, #2497）。
        // 汎用の失敗なので他の原因でも返るが、`error-detail-smb-other` の「Win32=31」では利用者に
        // 何も伝わらないため、観測した原因と対処を詳細文にする。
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
        // ERROR_LOGON_FAILURE / ERROR_INVALID_PASSWORD。誤ったパスワードは 86 で返ることがある
        // （`\\localhost\C$` へ存在しないユーザー・誤ったパスワードで 86 を実測, #2480）。
        // 認証の失敗として扱わないと、再入力ダイアログが出ずにエラー文だけで終わる。
        86 | 1326 => AppError::SmbAuthError {
            server: context.to_string(),
        },
        // ERROR_NETWORK_UNREACHABLE
        1231 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-network-unreachable", context),
            win32_code: Some(1231),
        },
        // ERROR_NOT_AUTHENTICATED。開発機の NAS は存在しない共有へ資格情報なしで接続すると
        // 67 でなくこれを返した（実在する共有は資格情報なしで通り、架空ユーザーでは 86 が先に
        // 返った, #2491）。資格情報ありで存在しない共有へ繋いだときの値と、ゲスト接続を許さない
        // 構成で実在する共有へ資格情報なしで繋いだときの値は未実測。観測した意味は共有名の誤りなので、
        // 67 と同じく `SmbAuthError` へは写さない（［再接続］の再入力ダイアログに回さない）。
        1244 => AppError::SmbConnectionError {
            message: detail("error-detail-smb-not-authenticated", context),
            win32_code: Some(1244),
        },
        code => AppError::SmbConnectionError {
            // `code` は文字列で渡す。数値のまま渡すと Fluent の数値整形に載り、桁区切りが
            // 入る実装へ変わった瞬間にエラーコードが `2,147,943,568` のように化ける
            // （現行の fluent-bundle では入らないことを実測済み）。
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
        // ERROR_INVALID_PASSWORD (86) → SmbAuthError（誤ったパスワードの実測値, #2480）
        let err = map_wnet_error(WIN32_ERROR(86), r"\\server\share");
        assert!(matches!(err, AppError::SmbAuthError { .. }));
    }

    #[test]
    fn test_smb_error_mapping_gen_failure() {
        // ERROR_GEN_FAILURE (31) は汎用の「Win32=31」でなく、直前の失敗の残りを伝える詳細文を付ける（#2497）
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
        // ERROR_NOT_AUTHENTICATED (1244) は認証失敗へ写さず、専用の詳細文を付ける（#2491）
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
