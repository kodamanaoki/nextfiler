//! Google Drive クラウドファイルシステム。
//!
//! 汎用 [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem)
//! に [`GoogleDriveProvider`] を差し込んだ型（[`GoogleDriveFileSystem`]）として提供する。
//! Google Drive はフラット id 系（`gdrive://{id}`、ルート `"root"`）で、id だけで
//! file/folder を判別できる（`mimeType == FOLDER_MIME`）ため取得は単一 `/files/{id}`
//! で済む。ページングは nextPageToken カーソル、move は複数親モデル
//! （`addParents`/`removeParents` PATCH）、`size` は JSON 文字列という Box とは別の
//! 固有点を provider 内で吸収する。delete/copy/move は件数ベースの逐次ループで、共通
//! ボディ（全ページ収集・件数ループ・trait ブリッジ）は汎用側が担う。

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "google_drive_filesystem/tests.rs"]
mod tests;

pub use provider::GoogleDriveProvider;

/// Google Drive 用の汎用ファイルシステム型。既存の呼び出し（`GoogleDriveFileSystem::new(auth)`）を
/// そのまま維持するための型エイリアス。
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;
