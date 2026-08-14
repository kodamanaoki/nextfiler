//! WebDAV の HTTP ステータス・reqwest エラーを [`AppError`] へ写像する（#870）。
//!
//! WebDAV は HTTP 拡張（RFC 4918）のため、失敗は主にステータスコードで表される。
//! FTP の応答文推定（`classify_550`）と違い、コードだけで種別が確定するものが多い。

use crate::domain::error::AppError;
use reqwest::{Response, StatusCode};

/// レスポンスの `Location` ヘッダーを取り出す（3xx の診断メッセージ用）。
///
/// ヘッダーが無い・ASCII として読めない場合は `None`。あくまで付加情報なので、
/// 取れなければ黙って省く（[`redirect_message`] が転送先無しの文面へ落ちる）。
pub fn location_header(response: &Response) -> Option<&str> {
    response
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()
}

/// 失敗ステータスを [`AppError`] へ写像する。
///
/// `context` は「どのパスへの何の操作か」を示す短い文字列で、メッセージへ含める
/// （例: `"PROPFIND /dav/docs"`）。`location` は 3xx 応答の `Location` ヘッダー
/// （持っていない呼び出し元は `None`）。
pub fn map_status(status: StatusCode, location: Option<&str>, context: &str) -> AppError {
    // 304 は転送先を持たず「リダイレクトされた」わけではないので通常の文面にする（本クライアントは
    // 条件付き要求を送らないため実際には来ないが、来たときに誤誘導しないため）。
    let message = if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
        redirect_message(status, location, context)
    } else {
        format!("{context}: HTTP {status}")
    };
    match status {
        // 401/407: 認証が必要／プロキシ認証。資格情報の誤りが典型。
        StatusCode::UNAUTHORIZED | StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
            AppError::AuthenticationError(message.into())
        }
        // 403: 認証は通ったが権限が無い。
        StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
        // 404/410: 対象が無い。
        StatusCode::NOT_FOUND | StatusCode::GONE => AppError::PathNotFound(message),
        // 405: MKCOL が既存コレクションに対して呼ばれた等（RFC 4918 9.3.1）。
        StatusCode::METHOD_NOT_ALLOWED => AppError::AlreadyExists(message),
        // 409: 中間コレクションが無い（親ディレクトリ未作成）。パス不正として扱う。
        StatusCode::CONFLICT => AppError::InvalidPath(message.into()),
        // 412: COPY/MOVE の Overwrite:F で宛先が既存。
        StatusCode::PRECONDITION_FAILED => AppError::AlreadyExists(message),
        // 423: LOCK 済み（ロックは本 Issue のスコープ外だが、他クライアントのロックには遭遇しうる）。
        StatusCode::LOCKED => AppError::PermissionDenied(message),
        // 507: 容量不足。
        StatusCode::INSUFFICIENT_STORAGE => AppError::Io(std::io::Error::other(message)),
        // 3xx もここへ落ちる（リダイレクトは自動追従しないためクライアントまで届く）。
        // パス指定の誤りとは限らない（http→https 昇格等）ので種別は Io のままにし、
        // 切り分けの手掛かりはメッセージ側（[`redirect_message`]）に載せる。
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// 3xx 応答のメッセージを組み立てる。
///
/// リダイレクトを自動追従しない設計（[`WebDavClient`] のモジュールドキュメント参照）では、
/// 3xx はそのまま失敗として表面化する。素の「HTTP 301」だけではユーザーに手掛かりが無いため、
/// 典型的な原因と、あれば転送先（`Location`）を併記する。転送先が分かると
/// 「コレクションの末尾 `/` 不足」か「ベース URL / スキームの誤り（http→https 昇格等）」かを
/// その場で切り分けられる。
///
/// [`WebDavClient`]: crate::infrastructure::webdav_filesystem::client::WebDavClient
fn redirect_message(status: StatusCode, location: Option<&str>, context: &str) -> String {
    let destination = match location {
        Some(loc) => format!(" -> {loc}"),
        None => String::new(),
    };
    format!(
        "{context}: HTTP {status}{destination} \
         (server redirected; check the trailing slash for collections, \
         or the base URL/scheme of the connection)"
    )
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
///
/// `location` は [`map_status`] と同じく 3xx の `Location` ヘッダー（[`location_header`]）。
pub fn status_to_io_error(
    status: StatusCode,
    location: Option<&str>,
    context: &str,
) -> std::io::Error {
    use std::io::ErrorKind;
    let kind = match status {
        StatusCode::UNAUTHORIZED
        | StatusCode::PROXY_AUTHENTICATION_REQUIRED
        | StatusCode::FORBIDDEN
        | StatusCode::LOCKED => ErrorKind::PermissionDenied,
        StatusCode::NOT_FOUND | StatusCode::GONE => ErrorKind::NotFound,
        _ => ErrorKind::Other,
    };
    std::io::Error::new(kind, map_status(status, location, context).to_string())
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
        return AppError::AuthenticationError(format!("{context}: {text}").into());
    }
    AppError::Io(std::io::Error::other(format!("{context}: {text}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_401_is_authentication_error() {
        assert!(matches!(
            map_status(StatusCode::UNAUTHORIZED, None, "PROPFIND /"),
            AppError::AuthenticationError(_)
        ));
    }

    #[test]
    fn test_403_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::FORBIDDEN, None, "PUT /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_404_and_410_are_path_not_found() {
        assert!(matches!(
            map_status(StatusCode::NOT_FOUND, None, "GET /a"),
            AppError::PathNotFound(_)
        ));
        assert!(matches!(
            map_status(StatusCode::GONE, None, "GET /a"),
            AppError::PathNotFound(_)
        ));
    }

    #[test]
    fn test_405_and_412_are_already_exists() {
        // MKCOL で既存、COPY/MOVE の Overwrite:F で宛先既存。
        assert!(matches!(
            map_status(StatusCode::METHOD_NOT_ALLOWED, None, "MKCOL /d"),
            AppError::AlreadyExists(_)
        ));
        assert!(matches!(
            map_status(StatusCode::PRECONDITION_FAILED, None, "MOVE /a"),
            AppError::AlreadyExists(_)
        ));
    }

    #[test]
    fn test_409_is_invalid_path() {
        // 中間コレクション欠如（親が無い）。
        assert!(matches!(
            map_status(StatusCode::CONFLICT, None, "MKCOL /a/b"),
            AppError::InvalidPath(_)
        ));
    }

    #[test]
    fn test_423_locked_is_permission_denied() {
        assert!(matches!(
            map_status(StatusCode::LOCKED, None, "DELETE /a"),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_context_is_included_in_message() {
        let err = map_status(StatusCode::NOT_FOUND, None, "PROPFIND /dav/docs");
        let text = format!("{err:?}");
        assert!(text.contains("PROPFIND /dav/docs"), "got {text}");
    }

    /// 3xx が素の「HTTP 301」で終わらず、原因の手掛かりを伴うこと（#962）。
    #[test]
    fn test_redirect_message_carries_diagnostic_hint() {
        for status in [
            StatusCode::MULTIPLE_CHOICES,
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            let err = map_status(status, None, "DELETE /dav/docs");
            let text = err.to_string();
            assert!(text.contains("redirected"), "{status}: got {text}");
            assert!(text.contains("trailing slash"), "{status}: got {text}");
            assert!(text.contains("base URL"), "{status}: got {text}");
            assert!(text.contains("DELETE /dav/docs"), "{status}: got {text}");
        }
    }

    #[test]
    fn test_redirect_message_includes_location_when_present() {
        let err = map_status(
            StatusCode::MOVED_PERMANENTLY,
            Some("https://nas.local/dav/docs/"),
            "DELETE /dav/docs",
        );
        let text = err.to_string();
        // 転送先が分かると「末尾 `/`」か「スキーム/ベース URL」かをその場で切り分けられる。
        assert!(text.contains("https://nas.local/dav/docs/"), "got {text}");
    }

    #[test]
    fn test_not_modified_is_not_described_as_a_redirect() {
        // 3xx だが転送先を持たない。「末尾 / を確認せよ」は無関係な誘導になる。
        let text = map_status(StatusCode::NOT_MODIFIED, None, "GET /a").to_string();
        assert!(!text.contains("redirected"), "got {text}");
    }

    #[test]
    fn test_redirect_is_io_error_not_path_error() {
        // http→https 昇格等もあるため、パス不正（InvalidPath）に決めつけない。
        assert!(matches!(
            map_status(StatusCode::MOVED_PERMANENTLY, None, "PUT /a"),
            AppError::Io(_)
        ));
    }

    #[test]
    fn test_redirect_reaches_transfer_streams_too() {
        // GET / PUT は末尾 `/` 再試行が効かない（対象がファイル）ため、
        // `Read` / `Write` 契約側でも同じ手掛かりが出ること。
        let err = status_to_io_error(
            StatusCode::MOVED_PERMANENTLY,
            Some("https://nas.local/dav/a.txt"),
            "GET /dav/a.txt",
        );
        let text = err.to_string();
        assert!(text.contains("redirected"), "got {text}");
        assert!(text.contains("https://nas.local/dav/a.txt"), "got {text}");
    }

    #[test]
    fn test_status_to_io_error_uses_display_not_debug() {
        // `{:?}`（Debug）だと `AuthenticationError("...")` のように型名が漏れる。
        // Display（thiserror の #[error(...)]）を使うこと。
        let err = status_to_io_error(StatusCode::UNAUTHORIZED, None, "GET /a");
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
                status_to_io_error(status, None, "PUT /a").kind(),
                ErrorKind::PermissionDenied,
                "{status} は PermissionDenied"
            );
        }
        for status in [StatusCode::NOT_FOUND, StatusCode::GONE] {
            assert_eq!(
                status_to_io_error(status, None, "GET /a").kind(),
                ErrorKind::NotFound,
                "{status} は NotFound"
            );
        }
        assert_eq!(
            status_to_io_error(StatusCode::INSUFFICIENT_STORAGE, None, "PUT /a").kind(),
            ErrorKind::Other
        );
    }

    #[test]
    fn test_unmapped_status_falls_back_to_io() {
        assert!(matches!(
            map_status(StatusCode::INTERNAL_SERVER_ERROR, None, "GET /a"),
            AppError::Io(_)
        ));
        assert!(matches!(
            map_status(StatusCode::INSUFFICIENT_STORAGE, None, "PUT /a"),
            AppError::Io(_)
        ));
    }
}
