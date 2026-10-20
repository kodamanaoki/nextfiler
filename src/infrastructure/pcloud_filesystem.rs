//! pCloud クラウドファイルシステム（#2534）。
//!
//! 汎用 [`RestCloudFileSystem`](crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem)
//! に [`PCloudProvider`] を差し込んだ型（[`PCloudFileSystem`]）として提供する。
//! pCloud はフラット id 系（`pcloud://d<folderid>` / `pcloud://f<fileid>`、ルートは `d0`）で、
//! **id の接頭辞が種別を表す**ので、Box のように `files` と `folders` を順に試す必要は無い。
//!
//! pCloud の API は失敗でも HTTP 200 を返し、本文の `result`（0=成功）で成否を伝える。また
//! アカウントごとにリージョン（`api.pcloud.com` / `eapi.pcloud.com`）の一方だけが通り、
//! 違う側へ投げた正しいトークンも 2094（不正なトークン）で返る。これらは provider の
//! `api_call` 1 か所に閉じる。

use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;

#[cfg(test)]
#[path = "pcloud_filesystem/tests.rs"]
mod tests;

pub use provider::PCloudProvider;

/// pCloud 用の汎用ファイルシステム型。
pub type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>;
