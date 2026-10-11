//! Seafile の HTTP ステータス・エラー本文・reqwest エラーを [`AppError`] へ写像する（#2537）。
//!
//! Seafile のエラー本文は経路によって形が違う（いずれも実測）。
//!
//! - `{"error_msg": "Library <id> not found."}` — 一般の API エラー
//! - `{"detail": "Invalid token"}` — 認証層（Django REST framework）のエラー
//! - `{"non_field_errors": ["Unable to login with provided credentials."]}` — ログインの失敗
//!
//! 本文から取り出した文言は詳細として載せるが、**種別はステータスで決める**（文言は
//! サーバーの版・言語設定で変わりうるため）。唯一の例外は 400 の `name invalid.`
//! （名前に `/` を含むなど）で、同じ 400 の中で「名前が悪い」を言えるのが本文しかない。

use crate::domain::error::AppError;
use reqwest::StatusCode;

/// Seafile が容量超過に使うステータス（標準の HTTP ステータスではない）。
const STATUS_STORAGE_QUOTA_EXCEEDED: u16 = 443;

/// 応答本文からエラー文言を取り出す。取り出せなければ `None`。
///
/// JSON なら `error_msg` → `detail` → `non_field_errors`（配列は `;` 連結）の順。
/// JSON でない本文（プロキシの HTML エラーページ等）は載せない。
pub fn extract_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body.trim()).ok()?;
    let object = value.as_object()?;
    for key in ["error_msg", "detail", "error"] {
        if let Some(text) = object.get(key).and_then(|v| v.as_str())
            && !text.is_empty()
        {
            return Some(text.to_string());
        }
    }
    let list = object.get("non_field_errors")?.as_array()?;
    let joined = list
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}

/// 応答のステータスと本文から [`AppError`] を作る。
///
/// `context` は「どの操作か」を示す短い文字列（例: `"GET /api2/repos/"`）。
pub fn map_error_response(status: StatusCode, body: &str, context: &str) -> AppError {
    let detail = extract_message(body);
    let message = match &detail {
        Some(text) => format!("{context}: HTTP {status}: {text}"),
        None => format!("{context}: HTTP {status}"),
    };
    match status.as_u16() {
        401 | 407 => AppError::AuthenticationError(message.into()),
        403 => AppError::PermissionDenied(message),
        404 | 410 => AppError::PathNotFound(message),
        400 if detail
            .as_deref()
            .is_some_and(|d| d.to_ascii_lowercase().contains("name invalid")) =>
        {
            AppError::InvalidFileName(message)
        }
        STATUS_STORAGE_QUOTA_EXCEEDED => AppError::Io(std::io::Error::other(format!(
            "{message} — the Seafile storage quota is exceeded"
        ))),
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// 失敗ステータスを [`std::io::Error`] へ写像する（`Read` / `Write` 契約用）。
///
/// 種別だけは近い [`ErrorKind`](std::io::ErrorKind) へ保つ。
pub fn to_io_error(status: StatusCode, body: &str, context: &str) -> std::io::Error {
    use std::io::ErrorKind;
    let app_error = map_error_response(status, body, context);
    let kind = match &app_error {
        AppError::PermissionDenied(_) | AppError::AuthenticationError(_) => {
            ErrorKind::PermissionDenied
        }
        AppError::PathNotFound(_) => ErrorKind::NotFound,
        AppError::AlreadyExists(_) => ErrorKind::AlreadyExists,
        _ => ErrorKind::Other,
    };
    std::io::Error::new(kind, app_error.to_string())
}

/// reqwest のエラーを [`AppError`] へ写像する。
///
/// 接続断・タイムアウトは [`AppError::Io`] の切断系 [`std::io::ErrorKind`] を保って返す
/// （S3 / WebDAV と同じ方針）。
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
    AppError::Io(std::io::Error::other(format!("{context}: {error}")))
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
