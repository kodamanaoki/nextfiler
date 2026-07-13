//! Dropbox クラウドファイルシステム。
//!
//! 汎用 [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem)
//! に [`DropboxProvider`] を差し込んだ型（[`DropboxFileSystem`]）として提供する。
//! Dropbox は階層パスベース（`https://www.dropbox.com/home/...` を API パスへ変換）で、
//! delete/copy/move は件数ベースの逐次ループ。provider は 1 件単位の API 呼び出しと
//! わずかなポリシー（`src.parent()` 由来の複製先・`file_name()` 由来の進捗表示名）だけを
//! 持ち込み、共通ボディは汎用側が担う。

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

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

#[cfg(test)]
mod tests {
    use super::header_safe_json;

    #[test]
    fn header_safe_json_keeps_ascii_unchanged() {
        let v = serde_json::json!({ "path": "/Work/Reports/Q1.txt", "mode": "add" });
        let s = header_safe_json(&v);
        assert!(s.is_ascii());
        // ASCII のみなので serde_json の出力と一致する
        assert_eq!(s, v.to_string());
    }

    #[test]
    fn header_safe_json_escapes_non_ascii() {
        let v = serde_json::json!({ "path": "/日本語.txt" });
        let s = header_safe_json(&v);
        // すべて ASCII に変換され、reqwest の HeaderValue に載せられる
        assert!(s.is_ascii(), "output must be ASCII-only, got: {}", s);
        // 「日」= U+65E5 が 日 にエスケープされる
        assert!(s.contains("\\u65e5"), "got: {}", s);
        assert!(!s.contains('日'));
        // 構造とパスの ASCII 部分は保持される
        assert!(s.contains("\"path\""));
        assert!(s.contains(".txt"));
    }

    #[test]
    fn header_safe_json_escapes_non_bmp_as_surrogate_pair() {
        // 絵文字 😀 = U+1F600 はサロゲートペア 😀 になる
        let v = serde_json::json!({ "path": "/😀.txt" });
        let s = header_safe_json(&v);
        assert!(s.is_ascii());
        assert!(s.contains("\\ud83d\\ude00"), "got: {}", s);
    }
}
