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
//! # 使う側は 3 つある
//!
//! - **検索の起点**（`search://` のバックエンド, #652）… 1 回だけ解決し、以後はその 1 つの
//!   基底 FS を走査・委譲に使う。
//! - **タグ集約の項目**（`tag://{id}`, #1318）… **項目ごとに**解決する。付与されたアイテムは
//!   あらゆる場所にあるので、1 つの基底では表せない。
//! - **タグ掃除**（#1319 / #2138）… 付与キーごとに背景スレッドで解決し、`try_exists` で
//!   実体を確かめる。門番を持たない [`resolve_location_unverified`](
//!   LocationFileSystemResolver::resolve_location_unverified) を使う。
//!
//! 使う側ごとに別々のトレイトを持たせない（かつては `SearchBaseResolver` という検索専用の
//! 名前だった）のは、**同じ 1 つの実装**（`SchemeLocationResolver`）が全部に答えるため。
//! 名前とメソッドを分けると、片方の契約だけを直したときにもう片方が取り残される。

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

    /// `location` の**場所**を読める `FileSystem` を返すが、`location` 自身の実在は確かめない
    /// （#2138）。[`resolve_location`](Self::resolve_location) は書庫（`archive://`）と
    /// シェル（`shell://`）で「そのパスが在るか」の門番を持ち、無ければ `PathNotFound` を
    /// 返す。呼ぶ側が自分で `try_exists` 等を引くとき（タグ掃除）はその門番が二重になり、
    /// 書庫では同じ書庫を 2 回開くうえ、門番の `Err` と「確かに無い」の区別が呼ぶ側に
    /// 届かない。エラーの契約は `resolve_location` と同じ（未ログイン・未設定は同じ `Err`）。
    fn resolve_location_unverified(
        &self,
        location: &VirtualPath,
    ) -> Result<Arc<dyn FileSystem>, AppError>;
}
