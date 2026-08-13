//! WebDAV ファイルシステム（#870）。`webdav://`（平文 HTTP）と `davs://`（HTTPS）。
//!
//! 1 実装で Nextcloud / ownCloud / Synology・QNAP 等の NAS / IIS など、WebDAV（RFC 4918）を
//! 話す多数のサーバーをカバーする。
//!
//! # 基盤を使わず独立実装する理由
//!
//! `docs/dev/development/filesystem_requirements.md` §4 の判断に従う。
//!
//! - **接続型 FS 基盤③**（[`ConnectionFileSystem`]）は「非 HTTP のステートフル接続を
//!   同期クレートで喋る」前提（tokio 非依存が設計原則）で、HTTP の WebDAV は乗らない。
//! - **クラウド基盤①**（[`RestCloudFileSystem`]）は「OAuth + REST-JSON + cursor ページング」
//!   前提で、WebDAV の PROPFIND / XML マルチステータス / パスベース操作とは構造が異なる。
//!
//! そこで `FileSystem` / [`WritableFileSystem`] を直接実装し、非同期 reqwest を
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async) で同期契約へ橋渡しする
//! （クラウド基盤と同じ async→sync 方式）。HTTP 接続の再利用は reqwest の内部プールが担うため、
//! 接続プール層は持たない。
//!
//! # モジュール構成
//!
//! - [`client`] — reqwest 上の薄い WebDAV クライアント（PROPFIND / GET / PUT / MKCOL /
//!   DELETE / COPY / MOVE、Basic / Digest 認証、`davs://` の証明書 TOFU）。
//! - [`digest`] — Digest 認証（RFC 7616）のチャレンジ解析とレスポンス算出（HTTP 非依存）。
//! - [`propfind`] — マルチステータス XML の解析（HTTP 非依存・単体テスト可）。
//! - [`transfer`] — 同期 `Read`/`Write` と非同期 HTTP を橋渡しする転送ストリーム。
//! - [`error`] — HTTP ステータス／reqwest エラーの [`AppError`](crate::domain::error::AppError) 写像。
//! - [`filesystem`] — `FileSystem` / [`WritableFileSystem`] の実装本体。
//! - [`repository`] — 接続プロファイル（JSON）と資格情報（DPAPI）の永続化。
//! - [`connections`] — アプリ全体で共有する接続ホルダー（スキーム解決の入口）。
//!
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem

pub mod client;
pub mod digest;
pub mod error;
pub mod filesystem;
pub mod propfind;

mod connections;
mod repository;
mod transfer;

// 実 WebDAV サーバーに依存するライブ検証（`#[ignore]`、CI 非対象）。
#[cfg(test)]
mod live_server_test;
// `client` / `transfer` のテストが共有するモックサーバー用ヘルパー。
#[cfg(test)]
mod test_support;

pub use client::{WEBDAV_DEFAULT_PORT_HTTP, WEBDAV_DEFAULT_PORT_HTTPS, WebDavClient};
pub use connections::{WebDavConnections, endpoint_profile};
pub use filesystem::WebDavFileSystem;
pub use repository::WebDavConnectionRepository;
