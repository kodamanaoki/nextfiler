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
use crate::domain::file_system::{EmptyDirRemoval, FileItem, NameEquivalence};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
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

/// 接続型の基底 FS が返したエラーが、そのフォルダー固有でなく**接続そのものの喪失**か（#1388）。
///
/// 4 プロトコルとも切断・タイムアウトは切断系の [`ErrorKind`](std::io::ErrorKind) を保った
/// `AppError::Io` へ写像している（プールの自動再接続と同じ基準、[`is_disconnect_io_error`]）。
/// 再接続そのものの失敗（接続拒否・到達不能）、認証の失敗、プールの無効化（#1593）も同じく、
/// 以降のどのフォルダーも読めないことを意味する。権限不足・不在はフォルダー固有なので含めない。
pub fn is_connection_lost(error: &AppError) -> bool {
    is_disconnect_io_error(error)
        || matches!(
            error,
            AppError::FileSystemRetired(_)
                | AppError::AuthenticationError(_)
                | AppError::CredentialsNotConfigured(_)
                | AppError::ConnectionNotRegistered(_)
                | AppError::ConnectionAmbiguous { .. }
                | AppError::DeviceNotConnected(_)
                | AppError::DeviceUnresponsive(_)
        )
        || matches!(
            error,
            AppError::Io(e) if matches!(
                e.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::NetworkDown
            )
        )
}

/// 転送（read/write）の間だけ 1 本のセッションを占有し、**転送完了後にプールへ返す**ための
/// RAII リース。
///
/// `open_read` / `open_write` が返すリーダー／ライターがこれを保持し、セッションへは
/// [`get`](Self::get) / [`get_mut`](Self::get_mut) 経由でアクセスする。リーダー／ライターが
/// drop されると、リースも drop され、**健全なら**保持していたセッションを返却コールバック経由で
/// プールへ戻す（次の転送で再利用され、SSH/FTP の再接続・再認証を避けられる）。
///
/// I/O が失敗しセッションが壊れた場合は、返す前に [`poison`](Self::poison) を呼ぶこと。返却
/// コールバックが破棄され、壊れたセッションがプールへ戻って再利用されるのを防ぐ。
///
/// 返却先（プール）に依存しないよう、返却手段は `FnOnce` として注入する（domain は infra の
/// プール型に依存しない）。
pub struct SessionLease<S: Send> {
    session: Option<S>,
    on_release: Option<Box<dyn FnOnce(S) + Send>>,
}

impl<S: Send> SessionLease<S> {
    /// セッションと「健全終了時にプールへ返す」コールバックからリースを作る。
    pub fn new(session: S, on_release: Box<dyn FnOnce(S) + Send>) -> Self {
        Self {
            session: Some(session),
            on_release: Some(on_release),
        }
    }

    /// リースが管理する（返却手段を持たない）セッションを作る。テストや、返却先が無い
    /// 単発転送のための簡便コンストラクタ。drop 時はセッションを閉じるだけ。
    pub fn detached(session: S) -> Self {
        Self {
            session: Some(session),
            on_release: None,
        }
    }

    /// 保持中のセッションを借用する。
    pub fn get(&self) -> &S {
        self.session
            .as_ref()
            .expect("session is present until drop")
    }

    /// 保持中のセッションを可変借用する（データチャネルの読み書きに使う）。
    pub fn get_mut(&mut self) -> &mut S {
        self.session
            .as_mut()
            .expect("session is present until drop")
    }

    /// セッションを壊れたものとして印を付け、drop 時にプールへ返さない（破棄する）。
    /// I/O エラーを伝播する前に呼ぶこと。
    pub fn poison(&mut self) {
        self.on_release = None;
    }
}

impl<S: Send> Drop for SessionLease<S> {
    fn drop(&mut self) {
        if let (Some(session), Some(on_release)) = (self.session.take(), self.on_release.take()) {
            on_release(session);
        }
        // poison 済み（on_release=None）ならセッションは drop され接続が閉じる。
    }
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
    /// read/write タイムアウトへ設定し、無応答サーバーでのハングを防ぐ。
    ///
    /// `credential` が `None` のときは匿名接続を試みる（対応しない provider は `Err` を返す）。
    /// FTP はパスワード `anonymous@nextfiler` でログインし（ユーザー名はプロファイルの値、空なら
    /// `anonymous`）、SFTP は資格情報必須なので
    /// [`AppError::AuthenticationError`] を返す（エージェントへも落ちない）。この規約はこの trait
    /// の中だけのもの: SMB はこの trait に乗らず、SMB で資格情報を渡さない接続は匿名ではなく
    /// ログオンセッションの既定の資格情報で接続する（`docs/dev/specs/filesystem/smb.md` §3.1）。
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

    /// サーバー側のパスが大文字小文字を区別するか（#970）。
    /// [`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem)
    /// が [`FileSystem::name_equivalence`](crate::domain::file_system::FileSystem::name_equivalence)
    /// としてそのまま公開する。
    ///
    /// 既定は [`NameEquivalence::Exact`]。接続型プロトコルの相手は POSIX 系サーバーが
    /// 大半で、`readme.txt` と `README.TXT` が共存しうるため。
    ///
    /// 非区別のサーバー（Windows 上の FTP サーバー等）を相手に宣言がずれても、衝突判定が
    /// ディレクトリ列挙の実表記と突き合わせる限り（一括リネームの通常経路）大小のみ変える改名は
    /// 従来どおり通る。ずれが誤検出（実行できるはずの改名を衝突として弾く）に出るのは、
    /// サーバーへ 1 件ずつ存在確認するフォールバック経路だけ。見逃して既存ファイルを失う側より
    /// 安全なため、既定は区別ありとする。
    fn name_equivalence(&self) -> NameEquivalence {
        NameEquivalence::Exact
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

    /// `path` のシンボリックリンク・`.` / `..` を解決した、サーバー上の実パスを返す（#2805）。
    ///
    /// `Ok(None)` は解決する手段が無い（FTP）こと。`Err` は通信の失敗（切断はプールが分類して
    /// 再接続する）。呼び出し側は解決できなければ入力のまま比べる。
    /// 1 往復かかるので、要る項目（衝突した項目）だけに使う。
    fn canonicalize(
        &self,
        _session: &Self::Session,
        _path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        Ok(None)
    }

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

    /// 空のディレクトリを 1 つ消す（#2029）。契約は
    /// [`WritableFileSystem::remove_empty_dir`](crate::domain::file_system::WritableFileSystem::remove_empty_dir)
    /// と同じ——**空でなければ必ず `Err`**。既定は「持たない」（何もしない）。
    fn remove_empty_dir(
        &self,
        _session: &Self::Session,
        _path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        Ok(EmptyDirRemoval::Unsupported)
    }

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

    /// 単一項目を `dest_parent` 配下へ移動する（`new_name` があれば改名）。
    ///
    /// POSIX `rename` を持つ SFTP は別ディレクトリへの移動をサーバーサイドで行える。既定は
    /// [`AppError::Unsupported`]（[`supports_native_transfer`](Self::supports_native_transfer)
    /// を `false` にすればクロス FS の copy+delete へフォールバックする）。
    ///
    /// `new_name` は [`copy_one`](Self::copy_one) と同じ意味（#1479）。**片方だけに持たせない**
    /// ——集中複写だけ名前が畳まれて集中移動は畳まれない、という割れ方をする。
    fn move_one(
        &self,
        _session: &Self::Session,
        _src: &Path,
        _dest_parent: &Path,
        _new_name: Option<&str>,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// 更新日時を書き換える。既定は [`AppError::Unsupported`]（#1828）。
    ///
    /// 実装するかどうかは
    /// [`timestamp_change_support`](Self::timestamp_change_support) の宣言と**対**にすること。
    /// 既定が `Ok(())` ではなく `Err` なのは、宣言だけして実装を忘れた provider が
    /// 「変更しましたが値は変わっていません」を返さないようにするため——共通層は宣言を見て
    /// 呼ぶか決めるので、宣言と実装が割れたときに黙って成功されるのが最も分かりにくい。
    fn update_modified_time(
        &self,
        _session: &Self::Session,
        _path: &Path,
        _mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        Err(AppError::Unsupported)
    }

    /// タイムスタンプ変更の対応範囲（#1828）。既定は [`TimestampSupport::None`]（非対応）。
    ///
    /// 接続型は**プロトコルごとに機構が違う**（SFTP は `SSH_FXP_SETSTAT`、FTP は任意拡張の
    /// `MFMT`）ため、共通層
    /// （[`ConnectionFileSystem`](crate::infrastructure::connection_filesystem::ConnectionFileSystem)）
    /// で一律に宣言できない。宣言はここ＝provider 側に置き、共通層はそれを素通しする
    /// （[`CloudProvider`] と同じ形）。
    ///
    /// `None` 以外を返す provider は
    /// [`update_modified_time`](Self::update_modified_time) を実装すること。
    fn timestamp_change_support(&self) -> crate::domain::file_system::TimestampSupport {
        crate::domain::file_system::TimestampSupport::None
    }

    // ─── I/O（リースで 1 本のセッションを占有する転送）─────────────────────────

    /// ダウンロード用のストリーミングリーダーを返す。
    ///
    /// [`SessionLease`] で 1 本の接続を占有し、返すリーダーがそれを保持する。FTP のように
    /// データ転送中は制御チャネルへ他コマンドを送れないプロトコルでも安全にストリーミングできる。
    /// リーダーが drop されるとリースも drop され、**健全なら**セッションはプールへ返却されて
    /// 次の転送で再利用される。I/O が失敗しセッションが壊れた場合は、リーダー内で
    /// [`SessionLease::poison`] を呼んで返却を抑止すること。
    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError>;

    /// アップロード用のライターを返す。`lease` の扱いは
    /// [`open_read`](Self::open_read) と同じ（1 本を占有し、健全終了でプールへ返す）。
    ///
    /// `size_hint` はアップロード予定の総バイト数。`progress_callback` はサーバーへ確定した
    /// 累積バイト数で呼ばれ、`cancellation_token` はチャンク間での中断に使う。
    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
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

    /// `create_file` が既存の実体を変えないと保証できるか（既定 `false`）。
    /// 意味は `WritableFileSystem::supports_exclusive_create` と同じで、
    /// `ConnectionFileSystem` がそのまま委譲する。
    fn supports_exclusive_create(&self) -> bool {
        false
    }

    /// 同一インスタンス内でサーバーサイド copy/move（[`copy_one`](Self::copy_one) /
    /// [`move_one`](Self::move_one)）を行えるか。
    ///
    /// **既定 `false`**。[`copy_one`](Self::copy_one) / [`move_one`](Self::move_one) の既定実装が
    /// [`AppError::Unsupported`] のため、既定のままだと同一 FS の copy/move はクロス FS
    /// ストリーミング経路（copy=download+upload、move=copy+delete）へフォールバックする。
    /// サーバーサイド操作を持つ provider は、**`copy_one` と `move_one` の双方を実装したうえで**
    /// `true` を返して opt-in する（片方だけ実装して `true` を返すと、未実装側が native 経路で
    /// 必ず失敗するため不可）。
    fn supports_native_transfer(&self) -> bool {
        false
    }

    /// 同一インスタンスの中で運ぶとき、出所の読み取りを閉じてからでないと書き込みを
    /// 始められないか（#2796）。
    ///
    /// **既定 `false`**。真を返すと、共通層のストリーミング転送は出所を一時ファイルへ読み切り、
    /// 読み取りを閉じてから宛先を開く。1 台への要求を 1 本ずつしか受けない端末（WPD）が、
    /// ダウンロードを開いたままの書き込み開始・改名（上書きの退避）を `ERROR_BUSY` で拒むため。
    fn needs_source_closed_before_write(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 接続そのものが無い・失われた状態は、検索やジョブの「残りを打ち切る」判定に入る。
    /// 未登録を表すバリアントを `CredentialsNotConfigured` から分けたとき（#2720）に、
    /// 新しい側が判定から漏れて、未接続の場所へ 1 件ずつ失敗を積む挙動へ戻らないように固定する。
    #[test]
    fn unconnected_and_lost_connections_stop_the_rest() {
        for err in [
            AppError::ConnectionNotRegistered("sftp://nas.local:22".into()),
            AppError::ConnectionAmbiguous {
                endpoint: "s3://s3.example.com:443".into(),
                count: 2,
            },
            AppError::CredentialsNotConfigured("Google Drive".into()),
            AppError::FileSystemRetired("sftp://nas.local:22".into()),
            AppError::DeviceNotConnected("Pixel 8".into()),
            AppError::DeviceUnresponsive("Pixel 8".into()),
            AppError::AuthenticationError("a".into()),
            AppError::Io(std::io::Error::from(ErrorKind::ConnectionReset)),
            AppError::Io(std::io::Error::from(ErrorKind::ConnectionRefused)),
        ] {
            assert!(is_connection_lost(&err), "{err:?}");
        }
    }

    /// 権限不足・不在はそのフォルダー固有なので打ち切らない。転送中で読めないデバイス
    /// （#2759）も、接続は生きていて転送が終われば通るので打ち切らない。
    #[test]
    fn folder_specific_errors_do_not_stop_the_rest() {
        for err in [
            AppError::PermissionDenied("/home/a".into()),
            AppError::PathNotFound("/home/a".into()),
            AppError::Io(std::io::Error::from(ErrorKind::NotFound)),
            AppError::DeviceBusy("Pixel 8".into()),
        ] {
            assert!(!is_connection_lost(&err), "{err:?}");
        }
    }
}
