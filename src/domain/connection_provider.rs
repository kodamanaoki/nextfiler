//! 接続型（非HTTP）プロトコル FS のプロトコル固有点を切り出すトレイト（#890）。
//!
//! クラウド FS の共通化（親 #689）で得た [`CloudProvider`] /
//! `GraphProvider` は「OAuth + reqwest によるステートレス HTTP」前提であり、
//! FTP（#871）・SFTP（#539）のような**ステートフル接続型プロトコル**は乗らない。
//! FTP はコマンド／データの 2 チャネル、SFTP は SSH セッション上のチャネルで、
//! **接続の確立・維持・再接続・プール**という HTTP に無いライフサイクル管理を要する。
//!
//! そこで、接続確立（#885 の [`Credential`] 使用）・接続プール／再利用・切断検出と
//! 再接続・タイムアウトを共通層
//! （[`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) /
//! [`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem)）
//! が担い、プロトコル固有点だけを本トレイトへ切り出す。新しい接続型プロトコルは、
//! 本トレイトを実装しスキームを登録するだけで、`FileSystem` /
//! [`WritableFileSystem`](crate::domain::file_system::WritableFileSystem) を得られる。
//!
//! # クラウド基盤との違い
//!
//! クラウド基盤が async（reqwest）を `block_on_async` で同期橋渡しするのに対し、SFTP/FTP の
//! 代表的な Rust クレート（`ssh2` / `suppaftp` の sync API）は**同期**であり、`FileSystem`
//! トレイト自体も同期のため、本基盤は tokio を挟まず**同期**で完結する
//! （共有セッションは `Mutex` で保護する）。
//!
//! [`CloudProvider`]: crate::infrastructure::rest_cloud_filesystem::CloudProvider

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::FileItem;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// エラーが「セッション断（再接続で回復しうる）」を示すかの既定判定。
///
/// ソケット由来の切断（`ConnectionReset` / `ConnectionAborted` / `BrokenPipe` /
/// `UnexpectedEof` / `TimedOut` / `NotConnected`）を再接続対象とみなす。SFTP/FTP の
/// クレートは下層ソケットのエラーをこれらの [`ErrorKind`] に写像するため、多くの provider は
/// [`ConnectionProvider::is_fatal_disconnect`] の実装として本関数をそのまま使える。
pub fn is_disconnect_io_error(error: &AppError) -> bool {
    matches!(
        error,
        AppError::Io(e) if matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::TimedOut
                | ErrorKind::NotConnected
        )
    )
}

/// 接続型プロトコル FS の固有点を切り出すトレイト（[`CloudProvider`] に相当）。
///
/// 接続プール・再接続・件数ベース進捗・`FileSystem` /
/// [`WritableFileSystem`] ブリッジは共通層が実装するため、provider は「1 本のセッション確立」と
/// 「セッションを借用した単位操作」、わずかなポリシーだけを実装すればよい。
///
/// 静的ディスパッチ（ジェネリック `P: ConnectionProvider`）で使い、最終的に
/// `Arc<dyn FileSystem>` へ型消去される。そのためトレイトオブジェクト化は不要で、
/// 関連型 [`Session`](Self::Session) を持てる。
///
/// [`CloudProvider`]: crate::infrastructure::rest_cloud_filesystem::CloudProvider
/// [`WritableFileSystem`]: crate::domain::file_system::WritableFileSystem
pub trait ConnectionProvider: Send + Sync + 'static {
    /// 確立済みのライブ接続セッション。
    /// [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) が保持し、
    /// 単位操作へ `&Session` として貸し出す。転送（read/write）では所有権ごと 1 本を貸し出す。
    ///
    /// `Send` を要求するのは、プール（`Mutex<Vec<Session>>`）を跨いで別スレッドの
    /// バックグラウンドジョブへ渡り得るため。
    type Session: Send;

    /// URL スキーム名（`"sftp"` / `"ftp"` 等）。
    fn scheme(&self) -> &str;

    /// 既定ポート番号（[`ConnectionProfile::port`] が `None` のとき使う）。
    fn default_port(&self) -> u16;

    /// `profile` + `credential` から 1 本のセッションを確立する（#885 の Credential を使用）。
    ///
    /// `timeout` は接続確立および以後の各操作へ適用する上限。実装は下層ソケットの
    /// read/write タイムアウトへ設定し、無応答サーバーでのハングを防ぐ。`credential` が
    /// `None` のときは匿名接続を試みる（対応しない provider は `Err` を返す）。
    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError>;

    /// このエラーがセッション断（再接続で回復しうる）を示すか。
    ///
    /// `true` のとき、[`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool)
    /// はそのセッションを捨て、1 回だけ再接続して操作を再試行する。多くの provider は
    /// [`is_disconnect_io_error`] をそのまま使える。
    fn is_fatal_disconnect(&self, error: &AppError) -> bool {
        is_disconnect_io_error(error)
    }

    // ─── データ面（`&Session` を借用する単位操作）─────────────────────────────

    /// ディレクトリ直下の項目を列挙する。
    ///
    /// 接続型プロトコル（SFTP `readdir` / FTP `LIST`）はクラウドのようなカーソルページングを
    /// 持たず 1 回で全件返すため、`Vec` で返す。表示順整形は [`finalize_listing`](Self::finalize_listing)
    /// が担う。
    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError>;

    /// 単一項目のメタデータを取得する。
    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError>;

    /// ディレクトリを `path` に作成し、実パスを返す。
    fn create_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<std::path::PathBuf, AppError>;

    /// 空ファイルを `parent` 配下に `base_name` で作成し、実パスを返す。
    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<std::path::PathBuf, AppError>;

    /// `target` を同一ディレクトリ内で `new_name` へ改名する。
    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError>;

    /// 単一項目を削除する（ディレクトリ／ファイルの別は provider が判定する）。
    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError>;

    /// 単一項目を `dest_parent` 配下へコピーする（`new_name` があれば改名）。
    ///
    /// 素の SFTP/FTP にはサーバーサイド copy が無く、多くの provider は
    /// [`supports_native_transfer`](Self::supports_native_transfer) を `false` にして
    /// クロス FS ストリーミング（download+upload）へ委ねる。既定は
    /// [`AppError::Unsupported`]。
    fn copy_one(
        &self,
        _session: &Self::Session,
        _src: &Path,
        _dest_parent: &Path,
        _new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 単一項目を `dest_parent` 配下へ移動する。
    ///
    /// POSIX `rename` を持つ SFTP は別ディレクトリへの移動をサーバーサイドで行える。既定は
    /// [`AppError::Unsupported`]（[`supports_native_transfer`](Self::supports_native_transfer)
    /// を `false` にすればクロス FS の copy+delete へフォールバックする）。
    fn move_one(
        &self,
        _session: &Self::Session,
        _src: &Path,
        _dest_parent: &Path,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 修正時刻を更新する（未対応の provider は既定の `Ok(())` で無視する）。
    fn update_modified_time(
        &self,
        _session: &Self::Session,
        _path: &Path,
        _mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        Ok(())
    }

    // ─── I/O（所有権ごと 1 本のセッションを消費する転送）───────────────────────

    /// ダウンロード用のストリーミングリーダーを返す。
    ///
    /// `session` を所有権ごと受け取り、返すリーダーがそれを保持する（転送中は 1 本の接続を
    /// 占有する）。FTP のようにデータ転送中は制御チャネルへ他コマンドを送れないプロトコルでも
    /// 安全にストリーミングできる。リーダーが drop されるとセッションも閉じる。
    fn open_read(
        &self,
        session: Self::Session,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// アップロード用のライターを返す。`session` の扱いは
    /// [`open_read`](Self::open_read) と同じ（所有権ごと 1 本を占有する）。
    ///
    /// `size_hint` はアップロード予定の総バイト数。`progress_callback` はサーバーへ確定した
    /// 累積バイト数で呼ばれ、`cancellation_token` はチャンク間での中断に使う。
    fn open_write(
        &self,
        session: Self::Session,
        path: &Path,
        size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError>;

    // ─── ポリシー hook（既定値あり）──────────────────────────────────────────

    /// 全件取得後の一覧整形（既定は無整形）。フォルダー優先＋名前順などをここで適用する。
    fn finalize_listing(&self, _items: &mut Vec<FileItem>) {}

    /// 進捗ダイアログ用の表示名（既定はパスの末尾要素）。
    fn progress_name(&self, path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    /// 書き込み前に実体（実ファイル）の作成が必要か（既定 `false`）。
    fn requires_create_before_write(&self) -> bool {
        false
    }

    /// 同一インスタンス内でサーバーサイド copy/move（[`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one)）を行えるか。
    ///
    /// 既定 `true`。素の SFTP/FTP のようにサーバーサイド copy を持たない provider は `false` を
    /// 返し、同一インスタンスの copy/move もクロス FS ストリーミング経路（download+upload、
    /// move は copy+delete）へ流す。
    fn supports_native_transfer(&self) -> bool {
        true
    }
}
