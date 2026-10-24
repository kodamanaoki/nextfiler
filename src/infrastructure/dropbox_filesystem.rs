//! Dropbox クラウドファイルシステム。
//!
//! 汎用 [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem)
//! に [`DropboxProvider`] を差し込んだ型（[`DropboxFileSystem`]）として提供する。
//! Dropbox は階層パスベース（`https://www.dropbox.com/home/...` を API パスへ変換）で、
//! delete/copy/move は件数ベースの逐次ループ。provider は 1 件単位の API 呼び出しと
//! わずかなポリシー（`src.parent()` 由来の複製先・`file_name()` 由来の進捗表示名）だけを
//! 持ち込み、共通ボディは汎用側が担う。

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

mod folder_trash;
pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
mod tests;

pub const API_BASE_URL: &str = "https://api.dropboxapi.com/2";
pub const CONTENT_BASE_URL: &str = "https://content.dropboxapi.com/2";

/// Dropbox 用の汎用ファイルシステム型。既存の呼び出し（`DropboxFileSystem::new(auth)`）を
/// そのまま維持するための型エイリアス。
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;

/// Dropbox 固有点を実装する provider。API ベース URL は汎用側の `base_url` が持つため、
/// ここでは content API（アップロード/ダウンロード）の追加ベース URL のみを保持する。
pub struct DropboxProvider {
    pub(super) content_base_url: String,
}

/// `Dropbox-API-Arg` ヘッダー用に JSON を ASCII セーフな文字列へ変換する。
///
/// reqwest の `HeaderValue` は非 ASCII バイトを許可しないため、`arg.to_string()`
/// をそのまま渡すと日本語などを含む Dropbox パスでヘッダー生成に失敗する。
/// Dropbox Content API は HTTP ヘッダーに JSON を載せる際、非 ASCII 文字を
/// `\uXXXX`（BMP 外はサロゲートペア）でエスケープした形式を受理するため、
/// それに変換する。
pub(super) fn header_safe_json(value: &serde_json::Value) -> String {
    let json = value.to_string();
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{:04x}", unit));
            }
        }
    }
    out
}
