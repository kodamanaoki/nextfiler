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

use crate::application::auth_service::AuthService;
use crate::domain::google_export::ExportFormatCell;
use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;
use std::sync::Arc;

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

/// 書き出し形式のセル（#1885）を差し込んで Google Drive の FS を作る。
///
/// **アプリの経路はここだけを通る。** 構築点は 3 か所——起動時のセッション復元（`main`）・
/// ログイン直後（`app_messages`）・ルーターの遅延生成（`scheme_provider`）——あり、どれも
/// [`CloudFileSystems`] が持つ**同じセル**を渡す。素の `new(auth)` は既定の形式で固まるので、
/// 設定を反映したい経路から呼んではいけない（残してあるのはテスト用）。
///
/// [`CloudFileSystems`]: crate::application::navigator::CloudFileSystems
pub fn google_drive_filesystem(
    auth: Arc<AuthService>,
    export_formats: ExportFormatCell,
) -> GoogleDriveFileSystem {
    GoogleDriveFileSystem::new(auth)
        .with_provider_setup(|provider| provider.set_export_formats(export_formats))
}
