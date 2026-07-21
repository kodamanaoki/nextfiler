//! WebDAV の HTTP ステータス・reqwest エラーを [`AppError`] へ写像する（#870）。
//!
//! WebDAV は HTTP 拡張（RFC 4918）のため、失敗は主にステータスコードで表される。
//! FTP の応答文推定（`classify_550`）と違い、コードだけで種別が確定するものが多い。

use crate::domain::error::AppError;
use reqwest::StatusCode;

/// 失敗ステータスを [`AppError`] へ写像する。
///
/// `context` は「どのパスへの何の操作か」を示す短い文字列で、メッセージへ含める
/// （例: `"PROPFIND /dav/docs"`）。
pub fn map_status(status: StatusCode, context: &str) -> AppError {
    let message = format!("{context}: HTTP {status}");
    match status {
        // 401/407: 認証が必要／プロキシ認証。資格情報の誤りが典型。
        StatusCode::UNAUTHORIZED | StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
            AppError::AuthenticationError(message)
        }
        // 403: 認証は通ったが権限が無い。
        StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
        // 404/410: 対象が無い。
        StatusCode::NOT_FOUND | StatusCode::GONE => AppError::PathNotFound(message),
        // 405: MKCOL が既存コレクションに対して呼ばれた等（RFC 4918 9.3.1）。
        StatusCode::METHOD_NOT_ALLOWED => AppError::AlreadyExists(message),
        // 409: 中間コレクションが無い（親ディレクトリ未作成）。パス不正として扱う。
        StatusCode::CONFLICT => AppError::InvalidPath(message),
        // 412: COPY/MOVE の Overwrite:F で宛先が既存。
        StatusCode::PRECONDITION_FAILED => AppError::AlreadyExists(message),
        // 423: LOCK 済み（ロックは本 Issue のスコープ外だが、他クライアントのロックには遭遇しうる）。
        StatusCode::LOCKED => AppError::PermissionDenied(message),
        // 507: 容量不足。
        StatusCode::INSUFFICIENT_STORAGE => AppError::Io(std::io::Error::other(message)),
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// 失敗ステータスを [`std::io::Error`] へ写像する（`Read` / `Write` 契約用）。
///
/// 転送ストリームは [`std::io::Read`] / [`std::io::Write`] を実装するため
/// [`AppError`] をそのまま返せない。メッセージは [`AppError`] の `Display`
/// （`thiserror` 由来。例: `Authentication error: ...`）を使い、`Debug` 表記が
/// そのままユーザーへ出るのを避ける。
///
/// あわせて種別を近い [`ErrorKind`](std::io::ErrorKind) へ落とす。上位で
/// `AppError::Io` に畳まれても、権限・不在の区別だけは保てるようにするため。
pub fn status_to_io_error(status: StatusCode, context: &str) -> std::io::Error {
    use std::io::ErrorKind;
    let kind = match status {
        StatusCode::UNAUTHORIZED
        | StatusCode::PROXY_AUTHENTICATION_REQUIRED
        | StatusCode::FORBIDDEN
        | StatusCode::LOCKED => ErrorKind::PermissionDenied,
        StatusCode::NOT_FOUND | StatusCode::GONE => ErrorKind::NotFound,
        _ => ErrorKind::Other,
    };
    std::io::Error::new(kind, map_status(status, context).to_string())
}

/// reqwest のエラーを [`AppError`] へ写像する。
///
/// 接続断・タイムアウトは [`AppError::Io`] の切断系 [`std::io::ErrorKind`] を保って返し、
/// 上位のリトライ判断（`is_disconnect_io_error` と同じ基準）を効かせられるようにする。
pub fn map_reqwest_error(error: reqwest::Error, context: &str) -> AppError {
    use std::io::ErrorKind;
    if error.is_timeout() {
        return AppError::Io(std::io::Error::new(
            ErrorKind::TimedOut,
            format!("{context}: {error}"),
        ));
    }
    if error.is_connect() {
        return AppError::Io(std::io::Error::new(
            ErrorKind::ConnectionRefused,
            format!("{context}: {error}"),
        ));
    }
    // TLS ハンドシェイク失敗（証明書 TOFU 拒否を含む）は認証系として明示する。
    // reqwest は TLS エラーを builder/request いずれにも分類しないことがあるため、
    // メッセージから判定する（best-effort。誤判定してもエラー種別＝表示文言のみ変わる）。
    let text = error.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
        return AppError::AuthenticationError(format!("{context}: {text}"));
    }
    AppError::Io(std::io::Error::other(format!("{context}: {text}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_401_is_authentication_error() {
        assert!(matches!(
            map_status(StatusCode::UNAUTHORIZED, "PROPFIND /"),
            AppError::AuthenticationError(_)
        ));
    }

    #[test]
    fn test_403_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::FORBIDDEN, "PUT /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_404_and_410_are_path_not_found() {
        assert!(matches!(
            map_status(StatusCode::NOT_FOUND, "GET /a"),
            AppError::PathNotFound(_)
        ));
        assert!(matches!(
            map_status(StatusCode::GONE, "GET /a"),
            AppError::PathNotFound(_)
        ));
    }

    #[test]
    fn test_405_and_412_are_already_exists() {
        // MKCOL で既存、COPY/MOVE の Overwrite:F で宛先既存。
        assert!(matches!(
            map_status(StatusCode::METHOD_NOT_ALLOWED, "MKCOL /d"),
            AppError::AlreadyExists(_)
        ));
        assert!(matches!(
            map_status(StatusCode::PRECONDITION_FAILED, "MOVE /a"),
            AppError::AlreadyExists(_)
        ));
    }

    #[test]
    fn test_409_is_invalid_path() {
        // 中間コレクション欠如（親が無い）。
        assert!(matches!(
            map_status(StatusCode::CONFLICT, "MKCOL /a/b"),
            AppError::InvalidPath(_)
        ));
    }

    #[test]
    fn test_423_locked_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::LOCKED, "DELETE /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_context_is_included_in_message() {
        let err = map_status(StatusCode::NOT_FOUND, "PROPFIND /dav/docs");
        let text = format!("{err:?}");
        assert!(text.contains("PROPFIND /dav/docs"), "got {text}");
    }

    #[test]
    fn test_status_to_io_error_uses_display_not_debug() {
        // `{:?}`（Debug）だと `AuthenticationError("...")` のように型名が漏れる。
        // Display（thiserror の #[error(...)]）を使うこと。
        let err = status_to_io_error(StatusCode::UNAUTHORIZED, "GET /a");
        let text = err.to_string();
        assert!(
            text.starts_with("Authentication error:"),
            "Display 表記であること: {text}"
        );
        assert!(
            !text.contains("AuthenticationError("),
            "Debug 表記が混ざらないこと: {text}"
        );
        assert!(text.contains("GET /a"), "文脈が含まれること: {text}");
    }

    #[test]
    fn test_status_to_io_error_preserves_kind() {
        use std::io::ErrorKind;
        // 上位で AppError::Io に畳まれても、権限・不在の区別は ErrorKind に残す。
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::LOCKED,
        ] {
            assert_eq!(
                status_to_io_error(status, "PUT /a").kind(),
                ErrorKind::PermissionDenied,
                "{status} は PermissionDenied"
            );
        }
        for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
            assert_eq!(
                status_to_io_error(status, "GET /a").kind(),
                ErrorKind::NotFound,
                "{status} は NotFound"
            );
        }
        assert_eq!(
            status_to_io_error(StatusCode::INSUFFICIENT_STORAGE, "PUT /a").kind(),
            ErrorKind::Other
        );
    }

    #[test]
    fn test_unmapped_status_falls_back_to_io() {
        assert!(matches!(
            map_status(StatusCode::INTERNAL_SERVER_ERROR, "GET /a"),
            AppError::Io(_)
        ));
        assert!(matches!(
            map_status(StatusCode::INSUFFICIENT_STORAGE, "PUT /a"),
            AppError::Io(_)
        ));
    }
}
