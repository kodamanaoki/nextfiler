//! MEGA（mega.nz）の接続型ファイルシステム（#2536）。
//!
//! # 基盤を使わず直接実装する理由
//!
//! MEGA はエンドツーエンド暗号で、サーバーはファイル名・属性・内容のどれも平文では持たない。
//! 一覧・転送のたびにクライアントが鍵を解いて属性や内容を復号する必要があり、#689 の
//! `CloudProvider`（OAuth + REST-JSON + cursor ページング）の形には乗らない。Seafile（#2537）・
//! S3（#407）と同じく `FileSystem` / `WritableFileSystem` を直接実装する（後続で追加）。
//!
//! # モジュール構成
//!
//! - [`crypto`] — HTTP を含まない純粋な暗号部品（AES の各モード・鍵導出・RSA の生復号・
//!   ファイル鍵・属性・MAC・チャンク境界・base64url）。**仕様の一次資料は MEGA SDK の
//!   C++ ソース**で、期待値は SDK の公式単体テストから取る。
//! - [`hashcash`] — ログイン時の PoW（`X-Hashcash`）の解決。
//! - [`client`] — reqwest 上の API クライアント（`cs` の送受信とリトライ・ログイン・セッションの
//!   保存と再開・ノード操作・転送用の生 HTTP）。
//! - [`error`] — API の負数コード・HTTP ステータス・reqwest エラーの `AppError` への写像。
//! - [`tree`] — `f` の応答を復号したノードツリー（HTTP を持たない純粋なデータ構造）。
//! - [`path`] — 境界パス（`/` と `/<ハンドル>/<ハンドル>/…`）とノードツリーの対応。
//! - [`transfer`] — 同期 `Read` / `Write` と暗号化した内容の HTTP 転送の橋渡し（復号と MAC 照合・
//!   チャンク送信と `flush` でのノード化）。
//! - [`filesystem`] — `FileSystem` / `WritableFileSystem` の実装（ツリーの取得と TTL・自分の操作の
//!   ツリーへの反映・衝突の事前確認）。
//! - `repository` — 接続プロファイル（JSON）とセッション（DPAPI）の永続化。
//! - `connections` — 接続の共有ホルダー（ログイン・登録・セッション再開・`ConnectionRegistry`）。
//!
//! # 資格情報はセッションだけ
//!
//! 保存するのは [`Credential::MegaSession`](crate::domain::credential::Credential::MegaSession) だけで、
//! **パスワードは保存しない**。2FA が有効なアカウントではパスワードを再利用できず、セッションなら
//! 再ログインなしで再開できる。セッションはログインごとに別物（Seafile のトークンと違い、
//! 他クライアントと共有されない）なので、接続の削除ではサーバー側のセッションも `sml` で閉じる。

pub mod client;
pub mod crypto;
pub mod error;
pub mod filesystem;
pub mod hashcash;
pub mod path;
pub mod transfer;
pub mod tree;

mod connections;
mod repository;

pub(crate) use connections::MEGA_SCHEME;
pub use connections::{LoginOutcome, MegaConnections, endpoint_profile};
pub use filesystem::MegaFileSystem;
pub use repository::MegaConnectionRepository;

#[cfg(test)]
mod live_server_test;
#[cfg(test)]
mod test_support;
