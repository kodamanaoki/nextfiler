//! Box クラウドファイルシステム。
//!
//! 汎用 [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem)
//! に [`BoxProvider`] を差し込んだ型（[`BoxFileSystem`]）として提供する。
//! Box はフラット id 系（`box://{id}`、ルート `"0"`）で、id だけでは file/folder を判別
//! できないため、取得・更新・削除・コピーの各操作で `/folders`↔`/files` の 404
//! フォールバックを provider 内で吸収する。delete/copy/move は件数ベースの逐次ループで、
//! 共通ボディ（全ページ収集・件数ループ・trait ブリッジ）は汎用側が担う。

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "box_filesystem/tests.rs"]
mod tests;

pub use provider::BoxProvider;

/// Box 用の汎用ファイルシステム型。既存の呼び出し（`BoxFileSystem::new(auth)`）を
/// そのまま維持するための型エイリアス。
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;
