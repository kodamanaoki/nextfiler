//! Seafile Web API の接続型ファイルシステム（#2537）。`seafile://`（HTTPS）/ `seafilehttp://`（平文 HTTP）。
//!
//! # 基盤を使わず直接実装する理由
//!
//! `docs/dev/development/filesystem_requirements.md` §1 の判断フローに従い、S3（#407）・
//! WebDAV（#870）と同じく `FileSystem` / `WritableFileSystem` を直接実装し、非同期 reqwest を
//! [`block_on_async`](crate::infrastructure::async_utils::block_on_async) で同期契約へ橋渡しする。
//!
//! - クラウド基盤①（`RestCloudFileSystem`）は OAuth 前提で、Seafile の「ユーザー名＋パスワード
//!   （＋2FA）で API トークンを得る」認証に合わない。
//! - 接続型基盤③（`ConnectionFileSystem`）は非 HTTP のステートフル接続用。
//!
//! # 資格情報はトークンだけ
//!
//! 保存するのは `Credential::ApiToken { username, token }` だけで、**パスワードは保存しない**。
//! 2FA が有効な利用者ではパスワードを再利用できないうえ、トークンは利用者ごとに 1 本で何度
//! ログインしても同じ値になる（実測）。そのため接続を削除してもトークンをサーバー側で失効
//! させない（失効させると同じ利用者の他クライアントまでログアウトする）。
//!
//! # ライブラリは repo_id で識別する
//!
//! 境界パスは `/<repo_id>/<ライブラリ内パス>`（`/` ＝ライブラリ一覧）。**同名のライブラリが
//! 並ぶ**（自分で同名を作れる・共有された物が自分の物と同名になる。実測）ので、ライブラリ名では
//! 識別できない。名前は表示にだけ使う。
//!
//! # 衝突でサーバーが黙って改名する（実測）
//!
//! 作成・改名・コピー・移動は、同名が在っても**失敗せず `x (1)` のように改名して成功する**
//! （応答の `obj_name` が実際の名前）。アップロードも `replace=0` なら別名になる。API の成否で
//! 衝突を検知できないので、FS 側で**事前に宛先の存在を確かめる**方針とする。本モジュールの
//! クライアントは実際に着地した名前をそのまま返す責務までを負い、要求した名前との食い違い
//! （競争で改名された）を黙って成功にしないのは呼び出し側（FS 実装）の仕事。
//!
//! # モジュール構成
//!
//! - [`path`] — 境界パス `/<repo_id>/<パス>` と (repo_id, ライブラリ内パス) の相互変換。
//! - [`error`] — HTTP ステータスと本文（`error_msg` / `detail` / `non_field_errors`）の
//!   [`AppError`](crate::domain::error::AppError) 写像。
//! - [`filesystem`] — `FileSystem` / `WritableFileSystem` の実装。
//! - [`client`] — reqwest 上の薄い Seafile クライアント（トークン認証・各 API）。
//! - [`transfer`] — 同期 `Read`/`Write` と非同期 HTTP を橋渡しする転送ストリーム。
//! - `repository` — 接続プロファイル（JSON）と API トークン（DPAPI）の永続化。
//! - `connections` — 接続の共有ホルダー（ログイン・登録・スキーム解決・`ConnectionRegistry`）。

pub mod client;
pub mod error;
pub mod filesystem;
pub mod path;

pub mod transfer;

mod connections;
mod repository;

pub use client::{
    AuthTokenOutcome, SEAFILE_DEFAULT_PORT_HTTP, SEAFILE_DEFAULT_PORT_HTTPS, SeafileClient,
    SeafileDirent, SeafileEndpoint, SeafileItemKind, SeafileRepo,
};
pub(crate) use connections::scheme_str;
pub use connections::{LoginOutcome, SeafileConnections, default_port, endpoint_profile};
pub use filesystem::SeafileFileSystem;
pub use path::SeafileLocation;
pub use repository::SeafileConnectionRepository;

#[cfg(test)]
mod live_server_test;
