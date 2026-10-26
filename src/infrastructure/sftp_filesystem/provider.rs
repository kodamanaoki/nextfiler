//! SFTP プロバイダー（#539）。接続型 FS 基盤（#890）の
//! [`ConnectionProvider`] を russh + russh-sftp で実装する。
//!
//! russh は async のため、プロバイダーが所有する tokio ランタイム上で各操作を
//! `block_on` して同期の [`ConnectionProvider`] 契約へ橋渡しする（呼び出しスレッドの文脈は
//! [`blocking`](super::blocking) が吸収する）。ランタイムは
//! **multi-thread** で、russh のセッション実行ループ（`tokio::spawn` で駆動）が
//! 操作の合間も生き続けるようにする（`File::Drop` の `close_nowait` 等を確実に処理）。
//!
//! 読み取り（`connect` / `list_dir` / `stat` / `open_read`）に加え、Phase 3 で**書き込み**
//! （`create_dir` / `create_file` / `rename` / `delete_one` / `open_write`）を実装する。
//!
//! # ネイティブ転送を opt-in しない理由
//!
//! 素の SFTP プロトコルにはサーバーサイド copy が無く（`rename` はあるが）、
//! [`supports_native_transfer`](ConnectionProvider::supports_native_transfer) の opt-in には
//! `copy_one` と `move_one` の**双方**の実装が要る。そのため既定（`false`）のままとし、同一
//! サーバー内の copy/move は共通層のクロス FS ストリーミング（copy=download+upload、
//! move=copy+delete）へフォールバックさせる。単一項目の改名（F2）はサーバーサイドの
//! [`rename`](ConnectionProvider::rename) で高速に行える。POSIX `rename` を使った同一サーバー
//! move のネイティブ最適化は後続 Issue（#949 とは別）で検討する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType, TimestampSupport};
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::sftp_filesystem::blocking;
use crate::infrastructure::sftp_filesystem::blocking::SftpRuntime;
use crate::infrastructure::sftp_filesystem::host_key::{CapturedHostKey, KnownHostsStore};
use crate::infrastructure::sftp_filesystem::session::{
    SftpSession, establish, map_sftp_error, probe_host_key,
};
use crate::infrastructure::sftp_filesystem::transfer::{SftpReader, SftpWriter};
use russh::client;
use russh_sftp::client::SftpSession as RusshSftpSession;
use russh_sftp::protocol::FileAttributes;
use russh_sftp::protocol::FileType as SftpFileType;
use russh_sftp::protocol::OpenFlags;
use russh_sftp::protocol::StatusCode;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// SFTP の既定ポート。
pub const SFTP_DEFAULT_PORT: u16 = 22;

/// [`ConnectionProvider`] の SFTP 実装。
pub struct SftpProvider {
    /// 共有 tokio ランタイム（russh の async をこの上で `block_on` する）。
    runtime: Arc<SftpRuntime>,
    /// ホスト鍵の TOFU 検証に使う known_hosts ストア。
    known_hosts: Arc<KnownHostsStore>,
    /// russh クライアント設定（アルゴリズム等）。
    config: Arc<client::Config>,
}

impl SftpProvider {
    /// 共有ランタイムと known_hosts ストアからプロバイダーを構築する。
    pub(crate) fn new(runtime: Arc<SftpRuntime>, known_hosts: Arc<KnownHostsStore>) -> Self {
        // キープアライブで無応答サーバーを検知する。接続確立（TCP＋ハンドシェイク）は
        // `establish` の `tokio::time::timeout` で、SFTP リクエスト（列挙・stat・read 等）は
        // russh-sftp 既定の 10 秒リクエストタイムアウトで、それぞれ上限化される。一方、
        // その間の **SSH トランス層**（認証・チャネル確立・サブシステム要求）には既定で上限が
        // 無いため、`keepalive_interval` ごとに ping し `keepalive_max` 回連続無応答で接続を
        // エラーにして、無応答サーバーでの無限ハングを防ぐ。`inactivity_timeout` は使わない
        // （アイドルのプール接続を切らないため。健全な相手はキープアライブに応答して生存する）。
        let config = client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            ..Default::default()
        };
        Self {
            runtime,
            known_hosts,
            config: Arc::new(config),
        }
    }

    /// 所有ランタイム上で future を同期実行する。
    ///
    /// 呼び出しスレッドの文脈は問わない（[`blocking::block_on`] が吸収する）。接続型 FS の操作
    /// （list_dir/stat/open_read やそれ経由の connect）は JobManager の**プレーンな OS スレッド**
    /// で走るのが主だが、`clipboardcopy`（#874）や外部への D&D（#597）は同じ操作を **UI
    /// スレッド**から同期に呼ぶ。UI スレッドは `#[tokio::main]` によりランタイムを駆動中なので、
    /// 素の `Runtime::block_on` は runtime-in-runtime パニック＝プロセス abort になる（#1324）。
    fn block_on<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        blocking::block_on(&self.runtime, fut)
    }

    /// 資格情報を事前検証する: `profile` + `credential` で 1 本接続し、認証まで通ったら
    /// セッションを破棄して `Ok(())` を返す。接続・認証・SFTP サブシステム確立のいずれかで
    /// 失敗すれば、その [`AppError`]（認証失敗なら [`AuthenticationError`](AppError::AuthenticationError)）
    /// を返す。
    ///
    /// 接続ダイアログのフロー＝**UI スレッド**（`#[tokio::main]` によりランタイムを駆動中）から
    /// 呼ばれるが、[`block_on`](Self::block_on) がスクラッチスレッドへ退避するため
    /// runtime-in-runtime パニックにはならない。
    pub fn validate_connection(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
        timeout: Duration,
    ) -> Result<(), AppError> {
        let host = profile.host.clone();
        let port = profile.port.unwrap_or(SFTP_DEFAULT_PORT);
        let user = profile.username.clone().unwrap_or_default();
        // セッションはスクラッチスレッド（ランタイムコンテキスト外）で確立し、その戻り時に
        // クロージャ内で drop する（close は russh 側で非ブロッキング＝close_nowait）。認証まで
        // 通れば `Ok(())`。
        self.block_on(async move {
            establish(
                self.config.clone(),
                &host,
                port,
                &user,
                Some(credential),
                self.known_hosts.clone(),
                timeout,
            )
            .await
            .map(|_session| ())
        })
    }

    /// ホスト鍵だけを取得する（TOFU 用）。認証前のハンドシェイクでサーバー提示鍵を捕捉し、
    /// known_hosts と照合した [`HostKeyStatus`](super::HostKeyStatus) 付きで返す。UI の TOFU
    /// ダイアログが受理判断に使う。UI スレッド（ランタイムを駆動中）から呼ばれるが、
    /// [`block_on`](Self::block_on) が退避を引き受ける。
    pub fn probe_host_key(
        &self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<CapturedHostKey, AppError> {
        self.block_on(probe_host_key(
            self.config.clone(),
            host,
            port,
            self.known_hosts.clone(),
            timeout,
        ))
    }
}

impl ConnectionProvider for SftpProvider {
    type Session = SftpSession;

    fn scheme(&self) -> &str {
        "sftp"
    }

    fn default_port(&self) -> u16 {
        SFTP_DEFAULT_PORT
    }

    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let host = profile.host.clone();
        let port = profile.port.unwrap_or(SFTP_DEFAULT_PORT);
        let user = profile.username.clone().unwrap_or_default();
        self.block_on(establish(
            self.config.clone(),
            &host,
            port,
            &user,
            credential,
            self.known_hosts.clone(),
            timeout,
        ))
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let dir = to_remote_path(path);
        let read_dir = self
            .block_on(session.sftp.read_dir(dir.clone()))
            .map_err(map_sftp_error)?;
        let mut items = Vec::new();
        for entry in read_dir {
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let metadata = entry.metadata();
            let child = join_remote(&dir, &name);
            items.push(FileItem::new(
                name,
                PathBuf::from(child),
                map_file_type(entry.file_type()),
                metadata.len(),
                metadata.modified().ok(),
                0,
            ));
        }
        Ok(items)
    }

    /// サーバーの `realpath` で最後の成分のリンクまで解決する（#2805。実 OpenSSH は存在しない
    /// 末尾も解決して返す）。失敗は `Err` で返し、呼び出し側（`canonicalize_path`）が入力へ
    /// 畳む。切断はプールが再接続して再試行する。
    fn canonicalize(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<Option<PathBuf>, AppError> {
        let resolved = self
            .block_on(session.sftp.canonicalize(to_remote_path(path)))
            .map_err(map_sftp_error)?;
        Ok(Some(PathBuf::from(resolved)))
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        let remote = to_remote_path(path);
        let metadata = self
            .block_on(session.sftp.metadata(remote.clone()))
            .map_err(map_sftp_error)?;
        Ok(FileItem::new(
            base_name(&remote),
            PathBuf::from(&remote),
            map_file_type(metadata.file_type()),
            metadata.len(),
            metadata.modified().ok(),
            0,
        ))
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let remote = to_remote_path(path);
        let file = self
            .block_on(lease.get().sftp.open(remote))
            .map_err(map_sftp_error)?;
        Ok(Box::new(SftpReader::new(self.runtime.clone(), file, lease)))
    }

    // ─── 書き込み（Phase 3）─────────────────────────────────────────────────

    /// `create_file` は O_EXCL（CREATE | EXCLUDE）で開くので既存を変えない（#2627）。
    /// 実サーバーでの確認は `live_exclusive_create_keeps_existing_content`（live test）。
    fn supports_exclusive_create(&self) -> bool {
        true
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let remote = to_remote_path(path);
        self.block_on(session.sftp.create_dir(remote))
            .map_err(map_sftp_error)?;
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let full = join_remote(&to_remote_path(parent), base_name);
        // CREATE | EXCLUDE | WRITE（O_EXCL）で開く（#2627）。既存なら切り詰めず失敗させる——
        // `create`（CREATE | TRUNCATE）だと既存の中身を空にしてしまう。開いたハンドルは
        // そのまま drop し、空ファイルを残して閉じる。
        let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        match self.block_on(session.sftp.open_with_flags(full.clone(), flags)) {
            Ok(_file) => {}
            Err(error) => {
                // SFTPv3 の OpenSSH は O_EXCL の既存衝突を汎用の `SSH_FX_FAILURE` で返す
                // （v5 以降は `FILE_ALREADY_EXISTS`）。NoSuchFile / PermissionDenied 以外なら
                // 同じセッションで実在を引き、あれば `AlreadyExists` に読み替える。
                let ambiguous = matches!(
                    &error,
                    russh_sftp::client::error::Error::Status(status)
                        if !matches!(
                            status.status_code,
                            StatusCode::NoSuchFile | StatusCode::PermissionDenied
                        )
                );
                if ambiguous
                    && self
                        .block_on(session.sftp.symlink_metadata(full.clone()))
                        .is_ok()
                {
                    return Err(AppError::AlreadyExists(full));
                }
                return Err(map_sftp_error(error));
            }
        }
        Ok(PathBuf::from(full))
    }

    fn rename(
        &self,
        session: &Self::Session,
        target: &Path,
        new_name: &str,
    ) -> Result<(), AppError> {
        let old = to_remote_path(target);
        let new = join_remote(&parent_remote(&old), new_name);
        self.block_on(session.sftp.rename(old, new))
            .map_err(map_sftp_error)
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        // ディレクトリは SFTP の `remove_dir` が空でないと失敗するため、配下を再帰削除してから
        // 親を消す。シンボリックリンクは辿らず（`symlink_metadata`）リンク自体を `remove_file` する。
        let remote = to_remote_path(path);
        self.block_on(delete_recursive(&session.sftp, remote))
    }

    /// `SSH_FXP_RMDIR` は空でないと `SSH_FX_FAILURE`（OpenSSH）を返すので、そのまま原語に乗る
    /// （#2029）。
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let remote = to_remote_path(path);
        self.block_on(session.sftp.remove_dir(remote))
            .map_err(map_sftp_error)
            .map(|()| EmptyDirRemoval::Removed)
    }

    /// **更新日時以外を動かせないときは送らない。** `SSH_FXP_SETSTAT` は立てたフラグの項目を
    /// まとめて適用するので、「更新日時だけ」を守れない状況では中止するしかない。断る条件は 2 つ:
    ///
    /// - **シンボリックリンク、およびリンクでないと確定できない応答**。v3 に `lsetstat` が無く
    ///   `SETSTAT` はリンクを辿るため、実行すると選んだリンクではなく**リンク先の実体**
    ///   （別ディレクトリにあるかもしれない）の日時が変わる。
    ///   [`update_timestamps`](crate::domain::file_system::WritableFileSystem::update_timestamps)
    ///   の契約はリンク自体を対象にすることなので、辿るくらいなら断る。**種別が分からないときも
    ///   断る**——`FileAttributes::is_symlink()` は種別ビットを `permissions` から読むので、
    ///   サーバーが `permissions` を省くと**リンクでも `false` を返す**（属性は任意フィールド）。
    ///   「リンクではない」を確かめずに送ると、その穴がそのままリンク先の書き換えになる。
    /// - **サーバーがアクセス日時を返さない項目**。`ACMODTIME` はアクセス日時と更新日時を
    ///   **対で送る**フラグで、russh-sftp は `atime` が `None` でもフラグを立てて 0
    ///   （1970-01-01）を書き出す。現在値を詰め直せない以上、送れば必ずアクセス日時を壊す。
    ///   SFTP の属性は任意フィールドなので、返さないサーバー／項目は実在しうる。
    ///
    /// 判定と現在値の取得は `symlink_metadata`（＝`SSH_FXP_LSTAT`）1 回で足りる——リンクでなければ
    /// `stat` と同じ値を返すため。
    fn update_modified_time(
        &self,
        session: &Self::Session,
        path: &Path,
        mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        let secs = to_sftp_seconds(mtime)?;
        let current = self
            .block_on(session.sftp.symlink_metadata(remote.clone()))
            .map_err(map_sftp_error)?;
        // `permissions` が無いと種別を判定できない（`is_symlink()` はそのとき `false` を返す）。
        // 「リンクではない」と言い切れない以上、送らない。
        if current.permissions.is_none() {
            log::info!(
                "SFTP: the server reports no permissions for {remote}; cannot rule out a symlink"
            );
            return Err(AppError::Unsupported);
        }
        if current.is_symlink() {
            log::info!("SFTP: refusing to set the modified time through a symlink: {remote}");
            return Err(AppError::Unsupported);
        }
        let Some(atime) = current.atime else {
            log::info!("SFTP: the server reports no access time for {remote}; not sending SETSTAT");
            return Err(AppError::Unsupported);
        };
        // `FileAttributes::empty()` から組む（`Default` は「ダミー属性」で size=0 /
        // permissions=0o777 が入っており、そのまま送るとファイルを切り詰めてモードも書き換える）。
        let mut attrs = FileAttributes::empty();
        attrs.atime = Some(atime);
        attrs.mtime = Some(secs);
        self.block_on(session.sftp.set_metadata(remote, attrs))
            .map_err(map_sftp_error)
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        // `SSH_FXP_SETSTAT` はプロトコル必須のオペレーションで、ファイルにもディレクトリにも効く。
        // 一方 SFTP v3 の属性は更新日時とアクセス日時しか持たない（作成日時が無い）ので
        // `ModifiedOnly`（#1828）。
        TimestampSupport::ModifiedOnly
    }

    fn open_write(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
        _size_hint: Option<u64>,
        progress_callback: Option<Arc<dyn Fn(u64) + Send + Sync>>,
        cancellation_token: Option<Arc<AtomicBool>>,
    ) -> Result<Box<dyn Write + Send>, AppError> {
        let remote = to_remote_path(path);
        // `create` で開く（CREATE | TRUNCATE | WRITE）。`requires_create_before_write` が false の
        // ため、共通層は事前に `create_file` を呼ばず直接ここへ来る（存在すれば切り詰める）。
        let file = self
            .block_on(lease.get().sftp.create(remote))
            .map_err(map_sftp_error)?;
        Ok(Box::new(SftpWriter::new(
            self.runtime.clone(),
            file,
            lease,
            progress_callback,
            cancellation_token,
        )))
    }

    // ─── ポリシー hook ─────────────────────────────────────────────────────

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // フォルダー優先＋名前昇順（大文字小文字無視）で並べる。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

/// [`ConnectionProvider`] へ渡される `&Path`（サーバー上の絶対パス）を、SFTP が使う
/// `/` 区切りの文字列へ変換する。Windows で `PathBuf` を経由してもセパレーターが
/// 混ざらないよう `\` を `/` へ正規化し、空なら root `/` にする。
///
/// # 呼び出し規約
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のサーバー絶対パス**（`/upload/sub`）で
/// あって、正規 URL（`sftp://user@host:22/upload/sub`）ではない。本関数は区切りを揃えるだけ
/// なので、URL を渡されても**それらしいサーバーパスに化けてしまう**。そこで規約違反を
/// [`debug_assert_server_path`] で検出して鳴らす（経緯は同関数のモジュール doc を参照）。
fn to_remote_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("SFTP", &s);
    if s.is_empty() { "/".to_string() } else { s }
}

/// [`SystemTime`](std::time::SystemTime) を SFTP v3 の秒（Unix 時刻・`u32`）へ変換する（#1828）。
///
/// v3 の `atime` / `mtime` は **32 ビット符号なし**なので、1970-01-01 より前と 2106-02-07 以降は
/// 表現できない。ダイアログの日時ピッカーはそこまで動かせるため、黙って丸めずエラーにする——
/// 丸めると「設定できました」と出たうえで別の日時が入る。
fn to_sftp_seconds(time: std::time::SystemTime) -> Result<u32, AppError> {
    let secs = time
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| out_of_range_error())?
        .as_secs();
    u32::try_from(secs).map_err(|_| out_of_range_error())
}

/// [`to_sftp_seconds`] の範囲外エラー。
fn out_of_range_error() -> AppError {
    AppError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "SFTP timestamps are 32-bit Unix seconds (1970-01-01 .. 2106-02-07)",
    ))
}

/// ディレクトリパスと子名を `/` で連結する（重複スラッシュを作らない）。
fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// サーバーパスの末尾要素（表示名）を返す。root `/` は `/` を返す。
fn base_name(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
}

/// サーバーパスの親ディレクトリを返す（`rename` の宛先組み立て用）。末尾スラッシュを除いて
/// 最後の `/` の前までを返し、親が root なら `/`、区切りが無ければ `/` を返す。
fn parent_remote(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

/// `path` を再帰削除する（ディレクトリは配下を先に消してから `remove_dir`）。
///
/// async 再帰のため戻り値を [`Box::pin`] する。`symlink_metadata` で種別を判定し、シンボリック
/// リンクは辿らずリンク自体を [`remove_file`](RusshSftpSession::remove_file) で消す（リンク先の
/// 実体は消さない）。ディレクトリ配下は各子について本関数を再帰呼び出しする。
fn delete_recursive<'a>(
    sftp: &'a RusshSftpSession,
    path: String,
) -> Pin<Box<dyn Future<Output = Result<(), AppError>> + Send + 'a>> {
    Box::pin(async move {
        let metadata = sftp
            .symlink_metadata(path.clone())
            .await
            .map_err(map_sftp_error)?;
        if metadata.file_type() == SftpFileType::Dir {
            let entries = sftp.read_dir(path.clone()).await.map_err(map_sftp_error)?;
            for entry in entries {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                delete_recursive(sftp, join_remote(&path, &name)).await?;
            }
            sftp.remove_dir(path).await.map_err(map_sftp_error)?;
        } else {
            sftp.remove_file(path).await.map_err(map_sftp_error)?;
        }
        Ok(())
    })
}

/// russh-sftp の [`FileType`](SftpFileType) をドメインの [`FileType`] へ写像する。
fn map_file_type(ft: SftpFileType) -> FileType {
    match ft {
        SftpFileType::Dir => FileType::Directory,
        SftpFileType::File => FileType::File,
        SftpFileType::Symlink => FileType::Symlink,
        SftpFileType::Other => FileType::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_remote_path_normalizes_separators() {
        assert_eq!(to_remote_path(Path::new("/home/user")), "/home/user");
        // Windows で PathBuf 経由に `\` が混ざっても `/` へ直す。
        assert_eq!(to_remote_path(Path::new(r"\home\user")), "/home/user");
        assert_eq!(to_remote_path(Path::new("")), "/");
    }

    /// 呼び出し規約（#963）: 正規 URL を渡されたらデバッグビルドで落ちる。コントローラーが
    /// `fs_boundary_path()` ではなく `to_path_buf()` を渡した取り違えを、サーバーのエラーでは
    /// なくここで検出するため。リリースでは `log::warn!` のみで続行する。
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "正規 URL が渡された")]
    fn test_to_remote_path_rejects_canonical_url() {
        let _ = to_remote_path(Path::new("sftp://tester@127.0.0.1:2222/upload"));
    }

    /// #2627: `create_file` は O_EXCL（CREATE | EXCLUDE）で開くので排他的作成を宣言する。
    /// 宣言と実装（`open_with_flags` のフラグ）は対。実サーバーでの裏付けは live test。
    #[test]
    fn sftp_declares_exclusive_create() {
        let runtime = Arc::new(SftpRuntime::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap(),
        ));
        let known_hosts = Arc::new(KnownHostsStore::with_path(std::path::PathBuf::from(
            "unused.json",
        )));
        let provider = SftpProvider::new(runtime, known_hosts);
        assert!(provider.supports_exclusive_create());
    }

    #[test]
    fn test_join_remote_no_double_slash() {
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("/home", "a.txt"), "/home/a.txt");
        assert_eq!(join_remote("/home/", "a.txt"), "/home/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/home/user/file.txt"), "file.txt");
        assert_eq!(base_name("/home"), "home");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("/dir/"), "dir");
    }

    #[test]
    fn test_parent_remote() {
        assert_eq!(parent_remote("/home/user/file.txt"), "/home/user");
        // 親が root。
        assert_eq!(parent_remote("/home"), "/");
        // 末尾スラッシュは無視する。
        assert_eq!(parent_remote("/home/user/"), "/home");
        // 区切りが無い相対名や root は root 扱い。
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote("name"), "/");
    }

    #[test]
    fn test_map_file_type() {
        assert_eq!(map_file_type(SftpFileType::Dir), FileType::Directory);
        assert_eq!(map_file_type(SftpFileType::File), FileType::File);
        assert_eq!(map_file_type(SftpFileType::Symlink), FileType::Symlink);
        assert_eq!(map_file_type(SftpFileType::Other), FileType::Unknown);
    }
}
