//! Amazon S3 / S3 互換ストレージのファイルシステム（#407）。`s3://`（HTTPS）/ `s3http://`（平文 HTTP）。
//!
//! 1 実装で AWS S3・Wasabi・Cloudflare R2・MinIO など、S3 API を話す多数のサービスを
//! カバーする。
//!
//! # 基盤を使わず独立実装する理由
//!
//! `docs/dev/development/filesystem_requirements.md` §1 の判断フローに従う。
//!
//! - **クラウド基盤①**（[`RestCloudFileSystem`]）は「OAuth + REST-JSON + cursor ページング」
//!   前提で、`CloudHttp` が 1 操作分のベアラートークンを持ち回る設計。S3 は
//!   **リクエストごとに AWS Signature Version 4 で署名**するため、この形に乗らない。
//! - **Graph 双子②** は Microsoft Graph 専用。
//! - **接続型基盤③**（[`ConnectionFileSystem`]）は「非 HTTP のステートフル接続を同期
//!   クレートで喋る」前提（tokio 非依存が設計原則）で、HTTP の S3 は乗らない。
//!
//! そこで WebDAV（#870）と同じく `FileSystem` / [`WritableFileSystem`] を直接実装し、
//! 非同期 reqwest を [`block_on_async`](crate::infrastructure::async_utils::block_on_async) で
//! 同期契約へ橋渡しする。HTTP 接続の再利用は reqwest の内部プールが担うため接続プール層は
//! 持たない。
//!
//! # 資格情報のモデル
//!
//! OAuth クラウド 5 種のような「1 サービス 1 アカウントをツリーに常設」ではなく、
//! **SMB / SFTP / FTP / WebDAV と同じ接続型ファミリー**として扱う。エンドポイントごとに
//! [`ConnectionProfile`] と [`Credential::AccessKey`] を持ち、資格情報は DPAPI 暗号化で
//! 保存する（`ネットワーク > S3 に接続` から追加）。AWS・Wasabi・R2・MinIO を**同時に**
//! 複数登録できる必要があるため、この形が要る。
//!
//! # キーとフォルダーの写像
//!
//! S3 のキー空間はフラットで、ディレクトリという概念は無い。`ListObjectsV2` に
//! `delimiter=/` を渡したときの `CommonPrefixes` をフォルダー、`Contents` をファイルとして
//! 見せる。フォルダーの作成は「`key/` という 0 バイトオブジェクトの `PUT`」で表す
//! （AWS コンソールと同じ慣習）。
//!
//! # モジュール構成
//!
//! - [`sigv4`] — AWS Signature Version 4 の署名計算（HTTP 非依存・単体テスト可）。
//! - [`xml`] — S3 の応答 XML 解析（HTTP 非依存・単体テスト可）。
//! - [`client`] — reqwest 上の薄い S3 クライアント（エンドポイント／リージョン／
//!   アドレス指定形式を保持し、各 API を送る）。
//! - [`error`] — HTTP ステータス／S3 のエラー XML の [`AppError`](crate::domain::error::AppError) 写像。
//! - [`transfer`] — 同期 `Read`/`Write` と非同期 HTTP を橋渡しする転送ストリーム。
//! - [`filesystem`] — `FileSystem` / [`WritableFileSystem`] の実装本体。
//! - [`repository`] — 接続プロファイル（JSON）と資格情報（DPAPI）の永続化。
//! - [`connections`] — アプリ全体で共有する接続ホルダー（スキーム解決の入口）。
//!
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem
//! [`RestCloudFileSystem`]: crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem
//! [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem
//! [`ConnectionProfile`]: crate::domain::connection_profile::ConnectionProfile
//! [`Credential::AccessKey`]: crate::domain::credential::Credential::AccessKey

pub mod client;
pub mod error;
pub mod filesystem;
pub mod path;
pub mod sigv4;
pub mod xml;

mod connections;
mod repository;
mod transfer;

// 実 S3 / S3 互換サーバーに依存するライブ検証（`#[ignore]`、CI 非対象）。
#[cfg(test)]
mod live_server_test;

pub use client::{S3_DEFAULT_PORT_HTTP, S3_DEFAULT_PORT_HTTPS, S3Client, S3Endpoint};
pub(crate) use connections::scheme_str;
pub use connections::{S3Connections, default_port, endpoint_profile};
pub use filesystem::S3FileSystem;
pub use repository::S3ConnectionRepository;
