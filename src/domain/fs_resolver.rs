//! ロケーション（[`VirtualPath`]）を、その場所を実際に読める [`FileSystem`] へ解決する
//! 一方向の入口（#652 / #1318）。
//!
//! ローカルしか読まない実装は `local_fs` を直接持てば済むが、クラウド
//! （Google Drive / OneDrive / SharePoint / Dropbox / Box）や接続型 FS を読むには、認証済み
//! トークン・接続キャッシュを抱えたその FS が要る。生成は遅延・認証依存で、その配線は
//! `SchemeProvider` レジストリ（application 層）が既に持っている。**そこへ戻って解決する
//! ための入口**がこのトレイトで、infrastructure 側の疑似 FS が application 層の具体
//! レジストリに依存しないようにする。
//!
//! # 使う側は 2 つある
//!
//! - **検索の起点**（`search://` のバックエンド, #652）… 1 回だけ解決し、以後はその 1 つの
//!   基底 FS を走査・委譲に使う。
//! - **タグ集約の項目**（`tag://{id}`, #1318）… **項目ごとに**解決する。付与されたアイテムは
//!   あらゆる場所にあるので、1 つの基底では表せない。
//!
//! 2 つに別々のトレイトを持たせない（かつては `SearchBaseResolver` という検索専用の名前
//! だった）のは、**同じ 1 つの実装**（`SchemeBaseResolver`）が両方に答えるため。名前と
//! メソッドを分けると、片方の契約だけを直したときにもう片方が取り残される。

use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use std::sync::Arc;

/// ロケーションを、そこを読める [`FileSystem`] へ解決する。
///
/// 解決は「まだどこにも居ない時点」の解決と同じ扱いで、**現在地の文脈は渡さない**。対象は
/// 現在地と無関係に URL から復元されるためで、アーカイブ FS の再利用のような文脈依存の
/// 最適化を効かせる根拠が無い（#1199 と同じ理由）。
pub trait LocationFileSystemResolver: Send + Sync {
    /// `location` を読める `FileSystem` を返す。未ログイン・未設定のクラウドでは、その
    /// 場所へ直接ナビゲートしたときと**同じエラー**を返す。
    fn resolve_location(&self, location: &VirtualPath) -> Result<Arc<dyn FileSystem>, AppError>;
}
