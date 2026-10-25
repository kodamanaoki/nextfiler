//! MEGA の API 負数コード・HTTP ステータス・reqwest エラーを [`AppError`] へ写像する（#2536）。
//!
//! MEGA の `cs` は失敗でも HTTP 200 を返し、本文の負数（`-9` など）が成否を伝える。要求全体の
//! エラーは本文が負数 1 つ、コマンド単位のエラーは応答配列の要素が負数になる。コードの意味は
//! SDK の `include/mega/types.h`（`ErrorCodes`）による。
//!
//! 写像の方針（種別は**コードで決める**。文言はサーバーの版で変わりうるため載せない）:
//!
//! | コード | 意味 | 写像 |
//! | --- | --- | --- |
//! | -6 | ETOOMANY | `sc` では「`sn` が古すぎる」＝`f` から取り直す（`ActionFetch::Resync`。#2757）。それ以外は `MegaError` |
//! | -9 | ENOENT | `PathNotFound` |
//! | -11 | EACCESS | `PermissionDenied` |
//! | -12 | EEXIST | `AlreadyExists` |
//! | -15 | ESID | `Unauthorized`（再ログインが要る） |
//! | -17 / -24 / -29 | 容量・転送クォータ | `MegaError`（クォータの種別を文言で区別） |
//! | -14 | EKEY（暗号の不整合） | `MegaError` |
//! | -16 | EBLOCKED | `MegaError` |
//! | その他 | — | `MegaError("<コード名>")` |

use crate::domain::error::AppError;
use reqwest::StatusCode;

/// MEGA の API が返した負数コード 1 つ。コマンド単位の失敗を呼び出し側が判別するための型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MegaApiError(pub i64);

pub const API_EINTERNAL: i64 = -1;
pub const API_EARGS: i64 = -2;
pub const API_EAGAIN: i64 = -3;
pub const API_ERATELIMIT: i64 = -4;
pub const API_ETOOMANY: i64 = -6;
pub const API_ENOENT: i64 = -9;
pub const API_EACCESS: i64 = -11;
pub const API_EEXIST: i64 = -12;
pub const API_EKEY: i64 = -14;
pub const API_ESID: i64 = -15;
pub const API_EBLOCKED: i64 = -16;
pub const API_EOVERQUOTA: i64 = -17;
pub const API_EGOINGOVERQUOTA: i64 = -24;
pub const API_EMFAREQUIRED: i64 = -26;
pub const API_EPAYWALL: i64 = -29;

impl MegaApiError {
    pub fn is(self, code: i64) -> bool {
        self.0 == code
    }

    /// SDK の `ErrorCodes` の名前（未知のコードは `API_E?`）。
    pub fn name(self) -> &'static str {
        code_name(self.0)
    }

    /// [`AppError`] へ写像する。`context` は「どの操作か」を示す短い文字列（例: `"f"`）。
    pub fn into_app_error(self, context: &str) -> AppError {
        map_api_error(self.0, context)
    }
}

/// コード名（SDK の `API_E*`）。
pub fn code_name(code: i64) -> &'static str {
    match code {
        0 => "API_OK",
        -1 => "API_EINTERNAL",
        -2 => "API_EARGS",
        -3 => "API_EAGAIN",
        -4 => "API_ERATELIMIT",
        -5 => "API_EFAILED",
        -6 => "API_ETOOMANY",
        -7 => "API_ERANGE",
        -8 => "API_EEXPIRED",
        -9 => "API_ENOENT",
        -10 => "API_ECIRCULAR",
        -11 => "API_EACCESS",
        -12 => "API_EEXIST",
        -13 => "API_EINCOMPLETE",
        -14 => "API_EKEY",
        -15 => "API_ESID",
        -16 => "API_EBLOCKED",
        -17 => "API_EOVERQUOTA",
        -18 => "API_ETEMPUNAVAIL",
        -19 => "API_ETOOMANYCONNECTIONS",
        -20 => "API_EWRITE",
        -21 => "API_EREAD",
        -22 => "API_EAPPKEY",
        -23 => "API_ESSL",
        -24 => "API_EGOINGOVERQUOTA",
        -25 => "API_EROLLEDBACK",
        -26 => "API_EMFAREQUIRED",
        -27 => "API_EMASTERONLY",
        -28 => "API_EBUSINESSPASTDUE",
        -29 => "API_EPAYWALL",
        -30 => "API_ESUBUSERKEYMISSING",
        _ => "API_E?",
    }
}

/// API の負数コードを [`AppError`] へ写像する。
pub fn map_api_error(code: i64, context: &str) -> AppError {
    let message = format!("{context}: {} ({code})", code_name(code));
    match code {
        API_ENOENT => AppError::PathNotFound(message),
        API_EACCESS => AppError::PermissionDenied(message),
        API_EEXIST => AppError::AlreadyExists(message),
        API_ESID => AppError::Unauthorized,
        API_EOVERQUOTA | API_EGOINGOVERQUOTA | API_EPAYWALL => AppError::MegaError(format!(
            "{message} — the MEGA storage quota is exceeded or the account is over its limit"
        )),
        API_EKEY => AppError::MegaError(format!("{message} — integrity (cryptographic) error")),
        API_EBLOCKED => AppError::MegaError(format!(
            "{message} — the resource or account is blocked by MEGA"
        )),
        _ => AppError::MegaError(message),
    }
}

/// 転送クォータ超過（`g` の `e: -17` + `tl`、データ転送の HTTP 509 + `X-MEGA-Time-Left`）。
/// `time_left_secs` が分かれば文言に含める（待てば解ける性質のため）。
pub fn transfer_quota_error(context: &str, time_left_secs: Option<u64>) -> AppError {
    match time_left_secs {
        Some(secs) => AppError::MegaError(format!(
            "{context}: the MEGA transfer quota is exceeded; try again in {secs} seconds"
        )),
        None => AppError::MegaError(format!("{context}: the MEGA transfer quota is exceeded")),
    }
}

/// データ転送（ダウンロード／アップロード）の HTTP 失敗ステータスを写像する。
///
/// 509 は転送クォータ超過（`time_left_secs` は `X-MEGA-Time-Left`）。404/410 はリンク失効として
/// `PathNotFound`、403 は `PermissionDenied`、それ以外は `MegaError`。
pub fn map_http_status(status: StatusCode, time_left_secs: Option<u64>, context: &str) -> AppError {
    let message = format!("{context}: HTTP {status}");
    match status.as_u16() {
        509 => transfer_quota_error(context, time_left_secs),
        404 | 410 => AppError::PathNotFound(message),
        403 => AppError::PermissionDenied(message),
        _ => AppError::MegaError(message),
    }
}

/// reqwest のエラーを [`AppError`] へ写像する。
///
/// 接続断・タイムアウトは [`AppError::Io`] の切断系 [`std::io::ErrorKind`] を保って返す
/// （Seafile / S3 / WebDAV と同じ方針）。**URL にセッション ID やアップロードトークンが載るので
/// `without_url` で落とす**。
pub fn map_reqwest_error(error: reqwest::Error, context: &str) -> AppError {
    use std::io::ErrorKind;
    let error = error.without_url();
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
