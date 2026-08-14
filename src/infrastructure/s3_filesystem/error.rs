//! S3 の HTTP ステータス・エラー XML・reqwest エラーを [`AppError`] へ写像する（#407）。
//!
//! WebDAV（#870）と違い、S3 は**同じステータスコードに複数の意味**を載せる
//! （403 は「権限が無い」だけでなく「署名が合わない」「時刻がずれている」でも返る）。
//! そのため本文の `<Error><Code>` を最優先で見て、無いときだけステータスへ落とす。
//! この区別は実運用の切り分けに効く——`SignatureDoesNotMatch` を単に
//! 「アクセスが拒否されました」と出すと、ユーザーはシークレットではなく権限設定を疑う。

use crate::domain::error::AppError;
use crate::infrastructure::s3_filesystem::xml;
use reqwest::StatusCode;

/// 応答の本文とステータスから [`AppError`] を作る。
///
/// `context` は「どのパスへの何の操作か」を示す短い文字列（例: `"GET /my-bucket/a.txt"`）。
/// `body` は応答本文（S3 のエラー XML。空でもよい）。
pub fn map_error_response(status: StatusCode, body: &str, context: &str) -> AppError {
    match xml::parse_error(body) {
        Some(error) => map_error_code(status, &error, context),
        // 本文が空／XML でない（プロキシの HTML エラーページ等）ときはステータスで判断する。
        None => map_status(status, context),
    }
}

/// `<Error><Code>` を [`AppError`] へ写像する。
///
/// 判定を**コード名**で行うのは、S3 が種別の違う失敗を同じステータスへまとめるため。
/// 知らないコードはステータスへフォールバックしつつ、メッセージにはコードと本文を残す
/// （S3 互換実装が独自コードを返しても情報が失われない）。
fn map_error_code(status: StatusCode, error: &xml::S3ErrorBody, context: &str) -> AppError {
    let message = format!("{context}: {} ({})", error.message, error.code);
    match error.code.as_str() {
        // 資格情報そのものが違う／署名がずれている。権限の問題と混ぜない。
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "InvalidSecurity" => {
            AppError::AuthenticationError(message.into())
        }
        // 端末の時計がずれていると署名は正しくても弾かれる。原因が資格情報でないことを
        // 伝えないと、ユーザーはキーを再発行して同じ失敗を繰り返す。
        "RequestTimeTooSkewed" => AppError::AuthenticationError(
            format!("{message} — check that this computer's clock is correct").into(),
        ),
        // リージョンが違うと署名の資格情報スコープが合わない。
        "AuthorizationHeaderMalformed" => AppError::AuthenticationError(
            format!("{message} — check the region of this connection").into(),
        ),
        "AccessDenied" | "AllAccessDisabled" => AppError::PermissionDenied(message),
        "NoSuchKey" | "NoSuchBucket" | "NoSuchUpload" => AppError::PathNotFound(message),
        "BucketAlreadyExists" | "BucketAlreadyOwnedByYou" => AppError::AlreadyExists(message),
        "InvalidBucketName" | "KeyTooLongError" | "InvalidObjectName" => {
            AppError::InvalidPath(message.into())
        }
        // バケットが別リージョンにある。エンドポイントの指定ミス。
        "PermanentRedirect" | "TemporaryRedirect" => AppError::Io(std::io::Error::other(format!(
            "{message} — the bucket lives in another region; \
             check the endpoint and region of this connection"
        ))),
        _ => match status {
            StatusCode::UNAUTHORIZED => AppError::AuthenticationError(message.into()),
            StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
            StatusCode::NOT_FOUND => AppError::PathNotFound(message),
            _ => AppError::Io(std::io::Error::other(message)),
        },
    }
}

/// エラー本文が無いときにステータスだけで写像する。
pub fn map_status(status: StatusCode, context: &str) -> AppError {
    let message = format!("{context}: HTTP {status}");
    match status {
        // 401 は S3 ではまれ（署名不正は 403）。プロキシが挟まる構成で来る。
        StatusCode::UNAUTHORIZED | StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
            AppError::AuthenticationError(message.into())
        }
        StatusCode::FORBIDDEN => AppError::PermissionDenied(message),
        StatusCode::NOT_FOUND | StatusCode::GONE => AppError::PathNotFound(message),
        StatusCode::CONFLICT => AppError::AlreadyExists(message),
        _ => AppError::Io(std::io::Error::other(message)),
    }
}

/// 失敗ステータスを [`std::io::Error`] へ写像する（`Read` / `Write` 契約用）。
///
/// 転送ストリームは [`std::io::Read`] / [`std::io::Write`] を実装するため
/// [`AppError`] をそのまま返せない。WebDAV の `status_to_io_error` と同じ役割で、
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
/// （WebDAV の `map_reqwest_error` と同じ方針）。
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
