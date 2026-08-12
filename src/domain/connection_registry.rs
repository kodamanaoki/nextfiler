//! 接続型 FS の保存済み接続を管理する抽象（#1329）。
//!
//! SFTP / FTP / WebDAV / S3 の各接続ホルダー（infrastructure 層）が実装し、接続管理 UI は
//! 本 trait 越しにだけ触る。プロトコルごとに異なる「エンドポイントの識別子」「TOFU 記録の
//! 有無」「実セッションを持つか」は実装側へ閉じ込め、UI からは一覧・切断・削除の 3 操作に
//! 見えるようにする。
//!
//! # 「切断」と「削除」の違い
//!
//! - [`disconnect`](ConnectionRegistry::disconnect): 現在確立しているセッションを閉じ、生成済みの
//!   [`FileSystem`](crate::domain::file_system::FileSystem) をキャッシュから外す。**保存済みの
//!   プロファイル・資格情報・TOFU 記録は残す**ため、次にそのパスへ移動すると自動で再接続する。
//! - [`forget`](ConnectionRegistry::forget): 切断したうえで、保存済みプロファイル・資格情報・
//!   TOFU 記録（ホスト鍵／サーバー証明書）まで消す。以後の移動は接続ダイアログへ誘導される。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::error::AppError;

/// 1 プロトコル分の保存済み接続を束ねるレジストリ。
///
/// 実装は infrastructure 層の接続ホルダー（`SftpConnections` など）。1 ホルダーが複数スキームを
/// 扱うことがある（FTP は `ftp` / `ftps`、WebDAV は `webdav` / `davs`、S3 は `s3` / `s3http`）。
pub trait ConnectionRegistry: Send + Sync {
    /// 保存済み接続プロファイルの一覧を返す。未保存なら空。
    fn list(&self) -> Vec<ConnectionProfile>;

    /// このエンドポイントの [`FileSystem`](crate::domain::file_system::FileSystem) を
    /// アプリが現在保持しているか（＝[`disconnect`](Self::disconnect) の対象になるか）。
    ///
    /// **ソケットが今この瞬間張られているかではない。** 接続型 FS はいずれも遅延接続で、
    /// 生成しただけでは繋がず、プールしたセッションはアイドルのまま保持される。UI の状態列は
    /// この定義のまま表示する。
    fn is_mounted(&self, profile: &ConnectionProfile) -> bool;

    /// セッションを閉じ、生成済み FS をキャッシュから外す。保存済みの設定は消さない。
    ///
    /// 未接続（`is_mounted` が false）でも呼んでよい（何もしない）。ペインが `Arc` を掴んだままでも
    /// アイドルセッションは閉じられ、次の操作で改めて接続される。
    fn disconnect(&self, profile: &ConnectionProfile);

    /// 切断したうえで、保存済みプロファイル・資格情報・TOFU 記録を削除する。
    ///
    /// 存在しないエントリに対して呼んでも成功する（冪等）。
    fn forget(&self, profile: &ConnectionProfile) -> Result<(), AppError>;
}
