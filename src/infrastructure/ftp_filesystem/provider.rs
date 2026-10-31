//! FTP / FTPS プロバイダー（#871）。接続型 FS 基盤（#890）の
//! [`ConnectionProvider`] を suppaftp（同期・rustls-ring）で実装する。
//!
//! `ftp://`（平文）と `ftps://`（Explicit TLS）を単一プロバイダーで扱い、TLS 昇格の要否は
//! 接続プロファイルの `scheme`（`"ftp"` / `"ftps"`）で判定する。FTPS の証明書は指紋 TOFU
//! （[`crate::infrastructure::cert_tofu`]）で検証する。suppaftp は同期のため tokio ランタイムは挟まない。
//!
//! # ネイティブ転送を opt-in しない理由
//!
//! 素の FTP プロトコルにはサーバーサイド copy が無く、
//! [`supports_native_transfer`](ConnectionProvider::supports_native_transfer) の opt-in には
//! `copy_one` と `move_one` の**双方**の実装が要る。そのため既定（`false`）のままとし、同一
//! サーバー内の copy/move は共通層のクロス FS ストリーミング（copy=download+upload、
//! move=copy+delete）へフォールバックさせる。単一項目の改名（F2）はサーバーサイドの
//! [`rename`](ConnectionProvider::rename)（RNFR/RNTO）で高速に行える。同一サーバー move の
//! RNFR/RNTO ネイティブ最適化は後続 Issue で検討する。

use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::connection_provider::{ConnectionProvider, SessionLease};
use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::domain::file_system::{EmptyDirRemoval, FileItem, FileType, TimestampSupport};
use crate::infrastructure::cert_tofu::{CapturedCert, CertMode, TrustedCertsStore};
use crate::infrastructure::fs_boundary::debug_assert_server_path;
use crate::infrastructure::ftp_filesystem::session::{
    FtpSession, establish, map_ftp_error, probe_cert,
};
use crate::infrastructure::ftp_filesystem::transfer::{FtpReader, FtpWriter, finish_upload};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use suppaftp::list::{File as FtpFile, ListParser};
use suppaftp::{FtpError, Status};

/// FTP の既定ポート（制御接続。Explicit FTPS も同じ 21）。
pub const FTP_DEFAULT_PORT: u16 = 21;

/// [`ConnectionProvider`] の FTP / FTPS 実装。
pub struct FtpProvider {
    /// FTPS のサーバー証明書 TOFU に使う信頼ストア。
    trusted_certs: Arc<TrustedCertsStore>,
    /// 接続確立のタイムアウト。
    connect_timeout: Duration,
    /// 各操作（read/write）のタイムアウト。
    op_timeout: Duration,
}

impl FtpProvider {
    /// 信頼ストアとタイムアウトからプロバイダーを構築する。
    pub fn new(
        trusted_certs: Arc<TrustedCertsStore>,
        connect_timeout: Duration,
        op_timeout: Duration,
    ) -> Self {
        Self {
            trusted_certs,
            connect_timeout,
            op_timeout,
        }
    }

    /// プロファイルが FTPS（`scheme == "ftps"`）かを返す。
    fn is_secure(profile: &ConnectionProfile) -> bool {
        profile.scheme.eq_ignore_ascii_case("ftps")
    }

    /// 資格情報を事前検証する: 1 本接続して認証まで通し、成功なら即座に切断する。
    ///
    /// 遅延接続の [`FileSystem`](crate::domain::file_system::FileSystem) は資格情報が誤っていても
    /// この時点では失敗せず、背景の初回列挙で初めて認証エラーになる。接続ダイアログのフローでは
    /// register の**前に**本関数で確かめ、失敗ならユーザーへ即時に提示して保存・キャッシュを回避する。
    /// FTPS は事前に [`trust_cert`](TrustedCertsStore::insert) 済みであること（TOFU 受理後に呼ぶ）。
    pub fn validate_connection(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        let host = &profile.host;
        let port = profile.port.unwrap_or(FTP_DEFAULT_PORT);
        let user = profile.username.as_deref().unwrap_or("");
        let (session, _cert) = establish(
            host,
            port,
            user,
            Some(credential),
            Self::is_secure(profile),
            self.trusted_certs.clone(),
            self.connect_timeout,
            self.op_timeout,
            CertMode::Strict,
            true,
        )?;
        // 認証まで通ったので即座に切断する（best-effort）。
        session.quit();
        Ok(())
    }

    /// FTPS の TOFU プローブ: サーバー証明書の指紋を捕捉して返す（UI の受理判断用）。
    pub fn probe_cert(&self, host: &str, port: u16) -> Result<CapturedCert, AppError> {
        probe_cert(
            host,
            port,
            self.trusted_certs.clone(),
            self.connect_timeout,
            self.op_timeout,
        )
    }

    /// `path` の 1 項目のメタデータを、親ディレクトリの列挙から引く。
    ///
    /// FTP には単一項目 stat コマンドが無い（`SIZE` はファイル限定、`MDTM` も同様）。親を LIST
    /// して名前一致する項目を返す。ルート `/` は合成のディレクトリ項目を返す。一覧の照合と
    /// 「無い」「分からない」の振り分けは [`stat_from_listing`]。
    fn stat_via_parent(&self, session: &FtpSession, path: &Path) -> Result<FileItem, AppError> {
        let remote = to_remote_path(path);
        if remote == "/" {
            return Ok(FileItem::new(
                "/".to_string(),
                PathBuf::from("/"),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
        let parent = parent_remote(&remote);
        let entries = list_dir_raw(session, &parent)?;
        stat_from_listing(entries, &parent, &remote)
    }
}

/// 親 `parent` の LIST 応答 `lines` から `remote` の項目を引く（[`FtpProvider::stat_via_parent`]
/// の照合部。純関数にしてあるのはモックの FTP サーバー無しで振り分けを固定するため）。
///
/// 名前一致する行があれば `Ok`。無いときは、**解析できない行が 1 行でもあれば
/// [`AppError::Io`]（分からない）**、全行が解析できたときだけ [`AppError::PathNotFound`]
/// （確かに無い）にする（#2162）。`PathNotFound` は `try_exists` が `Ok(false)` に写す唯一の
/// 種別で、タグ掃除の恒久削除（`is_confirmed_missing`）と表示中フォルダーの消滅判定
/// （`presence_from_app_error`）の根拠になる。非標準の LIST 形式を返すサーバー、あるいは
/// 一部の行だけ `parse_list_line` が受け付けないサーバーで、その行を黙って飛ばして「無い」と
/// 表明すると、実在する `ftp://` のキーが掃除される。
///
/// `ls -l` を素通しするサーバー（busybox ftpd 等）が先頭に出す要約行 `total N` は、**同じ一覧に
/// POSIX 形式の行が 1 つでもあるときだけ**非エントリ行として除外する（[`is_ls_total_header`]）。
/// 無条件に除外すると、裸の名前だけを返すサーバーで `total 12` という実在ファイルが唯一の
/// 行のとき、それを要約行として捨てて `PathNotFound` を返してしまう（防ぐはずの掃除が再発）。
/// 逆に要約行を解析不能に数えると、busybox 系では不在の stat が**常に** `Io` になり掃除も
/// 消滅判定も永久に効かなくなる。POSIX 行を伴わない `total N` だけの一覧（`ls -l` の空
/// ディレクトリか、裸の名前の `total 12` か）は区別できないので「分からない」側に数える。
/// 空白だけの行は常に無視する。
fn stat_from_listing(lines: Vec<String>, parent: &str, remote: &str) -> Result<FileItem, AppError> {
    let target_name = base_name(remote);
    let mut unparsable = 0usize;
    let mut posix_entries = 0usize;
    let mut ls_total_header = false;
    for (index, line) in lines.iter().enumerate() {
        match parse_list_line(line) {
            Some(file) if file.name() == target_name => {
                let child = join_remote(parent, file.name());
                return Ok(to_file_item(&file, &child));
            }
            Some(_) => {
                if ListParser::parse_posix(line).is_ok() {
                    posix_entries += 1;
                }
            }
            None if line.trim().is_empty() => {}
            None if index == 0 && is_ls_total_header(line) => ls_total_header = true,
            None => {
                // 生の行を残す。`list_dir` も同じ行を無言で捨てるので、ここで記録しないと
                // どのサーバーのどの行形式が `parse_list_line` を通らないのか後から分からない。
                log::warn!("FTP LIST of {parent}: unparsable line {line:?}");
                unparsable += 1;
            }
        }
    }
    if ls_total_header && posix_entries == 0 {
        log::warn!(
            "FTP LIST of {parent}: leading `total N` line without any POSIX entry; \
             cannot tell an ls summary from a bare file name"
        );
        unparsable += 1;
    }
    if unparsable > 0 {
        return Err(AppError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "FTP LIST of {parent} has {unparsable} unparsable line(s); \
                 cannot confirm {remote} is absent"
            ),
        )));
    }
    Err(AppError::PathNotFound(remote.to_string()))
}

/// `ls -l` の先頭要約 `total N` の形か。形だけの判定で、要約行として扱ってよいかは
/// [`stat_from_listing`] が一覧全体（POSIX 行の有無）から決める。
fn is_ls_total_header(line: &str) -> bool {
    line.trim()
        .strip_prefix("total ")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

impl ConnectionProvider for FtpProvider {
    type Session = FtpSession;

    fn scheme(&self) -> &str {
        // 単一プロバイダーで ftp/ftps を扱う。基底スキーム名を返す（情報用途）。
        "ftp"
    }

    fn default_port(&self) -> u16 {
        FTP_DEFAULT_PORT
    }

    fn connect(
        &self,
        profile: &ConnectionProfile,
        credential: Option<&Credential>,
        timeout: Duration,
    ) -> Result<Self::Session, AppError> {
        let host = &profile.host;
        let port = profile.port.unwrap_or(FTP_DEFAULT_PORT);
        let user = profile.username.as_deref().unwrap_or("");
        // 接続確立には呼び出し側指定の timeout を、各操作には provider の op_timeout を使う。
        let (session, _cert) = establish(
            host,
            port,
            user,
            credential,
            Self::is_secure(profile),
            self.trusted_certs.clone(),
            timeout,
            self.op_timeout,
            CertMode::Strict,
            true,
        )?;
        Ok(session)
    }

    /// 応答を途中まで読んで止まった失敗（[`FtpSession::run`]）のあとのセッションは、制御接続の
    /// 応答の同期がずれているので、プールへ戻さず閉じさせる（#2908）。
    fn is_reusable(&self, session: &Self::Session) -> bool {
        !session.is_broken()
    }

    fn list_dir(&self, session: &Self::Session, path: &Path) -> Result<Vec<FileItem>, AppError> {
        let dir = to_remote_path(path);
        let lines = list_dir_raw(session, &dir)?;
        let mut items = Vec::new();
        for line in lines {
            let Some(file) = parse_list_line(&line) else {
                continue;
            };
            let name = file.name();
            if name == "." || name == ".." || name.is_empty() {
                continue;
            }
            let child = join_remote(&dir, name);
            items.push(to_file_item(&file, &child));
        }
        Ok(items)
    }

    fn stat(&self, session: &Self::Session, path: &Path) -> Result<FileItem, AppError> {
        self.stat_via_parent(session, path)
    }

    fn create_dir(&self, session: &Self::Session, path: &Path) -> Result<PathBuf, AppError> {
        let remote = to_remote_path(path);
        session
            .run(|ftp| ftp.mkdir(&remote))
            .map_err(map_ftp_error)?;
        Ok(path.to_path_buf())
    }

    fn create_file(
        &self,
        session: &Self::Session,
        parent: &Path,
        base_name: &str,
    ) -> Result<PathBuf, AppError> {
        let full = join_remote(&to_remote_path(parent), base_name);
        // FTP に touch は無いため、空バイト列を STOR して空ファイルを作る（既存なら切り詰め）。
        // `put_file` は空のリーダーだと 1 度も書かず、FTPS で完了応答を 30 秒待つ（#2901）。
        session
            .run(|ftp| ftp.put_with_stream(&full).and_then(finish_upload))
            .map_err(map_ftp_error)?;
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
        session
            .run(|ftp| ftp.rename(&old, &new))
            .map_err(map_ftp_error)
    }

    fn delete_one(&self, session: &Self::Session, path: &Path) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        delete_recursive(session, &remote)
    }

    /// `RMD` は主要サーバー（vsftpd / ProFTPD / pyftpdlib / IIS）が `rmdir(2)` 相当で、空でないと
    /// 550 を返す（#2029）。
    fn remove_empty_dir(
        &self,
        session: &Self::Session,
        path: &Path,
    ) -> Result<EmptyDirRemoval, AppError> {
        let remote = to_remote_path(path);
        session
            .run(|ftp| ftp.rmdir(&remote))
            .map_err(map_ftp_error)
            .map(|_| EmptyDirRemoval::Removed)
    }

    fn update_modified_time(
        &self,
        session: &Self::Session,
        path: &Path,
        mtime: std::time::SystemTime,
    ) -> Result<(), AppError> {
        let remote = to_remote_path(path);
        let stamp = to_mfmt_timestamp(mtime)?;
        // `MFMT`（RFC 3659 の草案由来・任意拡張）。suppaftp はコマンドを持たないので
        // `custom_command` で直接送る。成功応答は 213（`213 Modify=<stamp>; <path>`）。
        session
            .run(|ftp| ftp.custom_command(format!("MFMT {stamp} {remote}"), &[Status::File]))
            .map(|_| ())
            .map_err(|e| map_mfmt_error(&remote, e))
    }

    fn timestamp_change_support(&self) -> TimestampSupport {
        // FTP に持てるのは更新日時だけ（`MFMT`。作成/アクセス日時のコマンドは無い）ので
        // `ModifiedOnly`（#1828）。
        //
        // **`MFMT` は任意拡張**で、受け付けるかはサーバー次第。実測（#1828）:
        //
        // - vsftpd（alpine, `delfer/alpine-ftp-server`）… `FEAT` に `MFMT` が無く `500 Unknown
        //   command.`。ファイルにもディレクトリにも効かない。
        // - pyftpdlib … ファイルは通り、値も読み戻せる。**ディレクトリは `550 ... is not
        //   retrievable`** で拒む。
        //
        // それでも `None` を宣言しないのは、`None` にすると対応サーバーでも入口ごと閉じて
        // しまうため——サーバーが受け付けるかは実際に送るまで分からない。失敗は
        // [`map_mfmt_error`] が返す（#939 のダイアログは失敗として報告し、#1486 のフォルダー
        // 日時保持はベストエフォートなので warn ログに落ちる）。
        TimestampSupport::ModifiedOnly
    }

    fn open_read(
        &self,
        lease: SessionLease<Self::Session>,
        path: &Path,
    ) -> Result<Box<dyn Read + Send>, AppError> {
        let remote = to_remote_path(path);
        let data = lease
            .get()
            .run(|ftp| ftp.retr_as_stream(&remote))
            .map_err(map_ftp_error)?;
        Ok(Box::new(FtpReader::new(data, lease)))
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
        let data = lease
            .get()
            .run(|ftp| ftp.put_with_stream(&remote))
            .map_err(map_ftp_error)?;
        Ok(Box::new(FtpWriter::new(
            data,
            lease,
            progress_callback,
            cancellation_token,
        )))
    }

    fn finalize_listing(&self, items: &mut Vec<FileItem>) {
        // フォルダー優先＋名前昇順（大文字小文字無視）。
        items.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

/// LIST の生の行ベクタを取得する（`stat`・`delete_recursive` からも使う）。
fn list_dir_raw(session: &FtpSession, dir: &str) -> Result<Vec<String>, AppError> {
    session
        .run(|ftp| ftp.list(Some(dir)))
        .map_err(map_ftp_error)
}

/// LIST の 1 行を [`FtpFile`] へ解析する。POSIX（`ls -l`）を優先し、失敗したら DOS 形式を試す。
/// どちらでも解析できなければ `None`。列挙（`list_dir`）と再帰削除は `None` の行を飛ばすが、
/// `stat` は「無い」を表明する根拠が要るので数える（[`stat_from_listing`]、#2162）。
fn parse_list_line(line: &str) -> Option<FtpFile> {
    ListParser::parse_posix(line)
        .or_else(|_| ListParser::parse_dos(line))
        .ok()
}

/// [`FtpFile`] とサーバー上の絶対パスから [`FileItem`] を作る。
fn to_file_item(file: &FtpFile, remote_path: &str) -> FileItem {
    let file_type = if file.is_directory() {
        FileType::Directory
    } else if file.is_symlink() {
        FileType::Symlink
    } else {
        FileType::File
    };
    FileItem::new(
        file.name().to_string(),
        PathBuf::from(remote_path),
        file_type,
        file.size() as u64,
        Some(file.modified()),
        0,
    )
}

/// `path` を再帰削除する（ファイルは `DELE`、ディレクトリは配下を先に消してから `RMD`）。
///
/// 種別は **`DELE` を先に試す**方式で判定する。`DELE` はファイルなら成功し、ディレクトリなら
/// 実質すべてのサーバーで 550 を返すため、失敗時にディレクトリとして再帰削除へフォールバックする。
/// 「`LIST <path>` が成功したらディレクトリ」という判定は使えない: vsftpd / proftpd 等は
/// `LIST <regular_file>` にそのファイル自身の行を返すため、ファイルをディレクトリと誤認して
/// 削除に失敗する。
fn delete_recursive(session: &FtpSession, remote: &str) -> Result<(), AppError> {
    // まず DELE（ファイル削除）を試す。成功すればファイルだった。
    match session.run(|ftp| ftp.rm(remote)) {
        Ok(()) => return Ok(()),
        // セッションが壊れた失敗（応答を途中まで読んで止まった・接続の異常）は、ディレクトリの
        // 合図ではない。LIST へ進むと `run` の `NotConnected` が返り、元の原因が消えるので、
        // ここで元のエラーを返す（#2908）。
        Err(e) if session.is_broken() => return Err(map_ftp_error(e)),
        Err(_) => {}
    }
    // DELE 失敗＝ディレクトリ（またはアクセス不可）。配下を列挙して再帰削除し、最後に RMD する。
    // ここで LIST が失敗する場合は真のエラー（存在しない・権限不足）なので伝播する。
    let lines = session
        .run(|ftp| ftp.list(Some(remote)))
        .map_err(map_ftp_error)?;
    for line in lines {
        let Some(file) = parse_list_line(&line) else {
            continue;
        };
        let name = file.name();
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        delete_recursive(session, &join_remote(remote, name))?;
    }
    session.run(|ftp| ftp.rmdir(remote)).map_err(map_ftp_error)
}

/// `&Path`（サーバー上の絶対パス）を FTP が使う `/` 区切りの文字列へ変換する。
/// Windows で `PathBuf` 経由に `\` が混ざっても `/` へ正規化し、空なら root `/` にする。
///
/// # 呼び出し規約
///
/// 渡すのは **`VirtualPath::fs_boundary_path()` 由来のサーバー絶対パス**（`/pub/example`）で
/// あって、正規 URL（`ftp://user@host:21/pub/example`）ではない。本関数は区切りを揃えるだけ
/// なので、URL を渡されても**それらしいサーバーパスに化けてしまう**。そこで規約違反を
/// [`debug_assert_server_path`] で検出して鳴らす（経緯は同関数のモジュール doc を参照）。
fn to_remote_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    debug_assert_server_path("FTP", &s);
    if s.is_empty() { "/".to_string() } else { s }
}

/// `MFMT` の日時引数（`YYYYMMDDHHMMSS`・**UTC**）を組む（#1828）。
///
/// RFC 3659 の時刻表現は GMT 固定で、ローカル時刻を送るとサーバーがずれた値を書き込む。
/// 秒未満は表現できないので切り捨てる（`MFMT` の粒度が秒のため）。
fn to_mfmt_timestamp(mtime: std::time::SystemTime) -> Result<String, AppError> {
    let secs = match mtime.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        // 1970 年より前。`Err` の持つ差分は「エポックまでの長さ」なので符号を反転する。
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    };
    let stamp = secs
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .ok_or_else(|| {
            AppError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "timestamp is out of range for FTP MFMT",
            ))
        })?;
    Ok(stamp.format("%Y%m%d%H%M%S").to_string())
}

/// `MFMT` の失敗を写像する（#1828）。
///
/// **未対応（500 / 502 / 504）は [`AppError::Unsupported`]** にする。`MFMT` は任意拡張で、
/// 「このサーバーは日時を変えられない」は経路の失敗ではなく能力の不在だから。応答本文は
/// `Unsupported` に載らないので、切り分けのためにここでログへ残す。それ以外（550 の権限不足・
/// ディレクトリ拒否など）は通常の写像に委ねる。
fn map_mfmt_error(remote: &str, error: FtpError) -> AppError {
    if let FtpError::UnexpectedResponse(resp) = &error
        && matches!(
            resp.status,
            Status::BadCommand | Status::NotImplemented | Status::NotImplementedParameter
        )
    {
        log::info!(
            "FTP MFMT is not supported by this server (path={remote}, status={:?}): {}",
            resp.status,
            String::from_utf8_lossy(&resp.body).trim()
        );
        return AppError::Unsupported;
    }
    map_ftp_error(error)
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

/// サーバーパスの親ディレクトリを返す（`rename` の宛先組み立て・`stat` 用）。
fn parent_remote(remote: &str) -> String {
    let trimmed = remote.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::exists_from_lookup;

    #[test]
    fn test_to_remote_path_normalizes_separators() {
        assert_eq!(to_remote_path(Path::new("/pub/files")), "/pub/files");
        assert_eq!(to_remote_path(Path::new(r"\pub\files")), "/pub/files");
        assert_eq!(to_remote_path(Path::new("")), "/");
    }

    /// 呼び出し規約（#963）: 正規 URL を渡されたらデバッグビルドで落ちる。コントローラーが
    /// `fs_boundary_path()` ではなく `to_path_buf()` を渡した取り違えを、サーバーのエラーでは
    /// なくここで検出するため。リリースでは `log::warn!` のみで続行する。
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "正規 URL が渡された")]
    fn test_to_remote_path_rejects_canonical_url() {
        let _ = to_remote_path(Path::new("ftp://demo@test.rebex.net:21/pub"));
    }

    /// FTP は更新日時だけ変えられる（`MFMT`）と宣言する（#1828）。
    ///
    /// `None` へ戻すと #939 のダイアログが日時欄ごと閉じ、#1486 のフォルダー日時保持は宛先が
    /// FTP のとき黙って何もしなくなる。実装（`update_modified_time`）と対で固定する。
    #[test]
    fn test_timestamp_change_support_is_modified_only_for_ftp() {
        let provider = FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(std::path::PathBuf::from(
                "unused.json",
            ))),
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        assert_eq!(
            provider.timestamp_change_support(),
            TimestampSupport::ModifiedOnly
        );
    }

    /// FTP の空 STOR は既存を切り詰めるので、排他的作成を宣言してはならない（#2627）。
    /// `true` にするとチェックサム作成が FTP でも有効になり、同名の既存ファイルを空にしうる。
    #[test]
    fn ftp_does_not_declare_exclusive_create() {
        let provider = FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(std::path::PathBuf::from(
                "unused.json",
            ))),
            Duration::from_secs(1),
            Duration::from_secs(1),
        );
        assert!(!provider.supports_exclusive_create());
    }

    /// `MFMT` の日時は **UTC**（RFC 3659 の時刻表現は GMT 固定）。ローカル時刻で送ると
    /// サーバーがそのままずれた値を書き込む——サーバー側の応答は 213 で成功するので、
    /// **ずれは実行時には見えない**。ここで固定する（#1828）。
    #[test]
    fn test_to_mfmt_timestamp_is_utc() {
        // 2021-01-01T00:00:00Z。
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_609_459_200);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "20210101000000");
        // エポックそのもの。
        assert_eq!(
            to_mfmt_timestamp(std::time::UNIX_EPOCH).unwrap(),
            "19700101000000"
        );
    }

    /// 秒未満は切り捨てる（`MFMT` の粒度は秒）。繰り上げると 1 秒先の日時が入る。
    #[test]
    fn test_to_mfmt_timestamp_truncates_subseconds() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_609_459_200_999);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "20210101000000");
    }

    /// エポック以前も表せる（`MFMT` に下限は無い。受理するかはサーバー次第）。
    #[test]
    fn test_to_mfmt_timestamp_handles_pre_epoch() {
        let t = std::time::UNIX_EPOCH - std::time::Duration::from_secs(1);
        assert_eq!(to_mfmt_timestamp(t).unwrap(), "19691231235959");
    }

    /// 未対応サーバーの 500 / 502 / 504 は [`AppError::Unsupported`]（#1828）。
    ///
    /// `MFMT` は任意拡張なので、これは経路の失敗ではなく能力の不在。他の 5xx と同じ
    /// [`AppError::Io`] に混ぜると、呼び出し側が「サーバーが対応していない」を見分けられない。
    #[test]
    fn test_map_mfmt_error_reports_unsupported_for_unimplemented_command() {
        for status in [
            Status::BadCommand,
            Status::NotImplemented,
            Status::NotImplementedParameter,
        ] {
            let err = map_mfmt_error("/pub/a.txt", unexpected(status, "Command not understood"));
            assert!(
                matches!(err, AppError::Unsupported),
                "{status:?} should map to Unsupported, got {err:?}"
            );
        }
    }

    /// 550 は従来どおりの写像（権限不足 / 存在しない）。ディレクトリを拒むサーバーもここへ来る。
    #[test]
    fn test_map_mfmt_error_keeps_ordinary_mapping_for_other_failures() {
        let err = map_mfmt_error(
            "/pub/a.txt",
            unexpected(Status::FileUnavailable, "Permission denied"),
        );
        assert!(matches!(err, AppError::PermissionDenied(_)), "{err:?}");
    }

    fn unexpected(status: Status, body: &str) -> FtpError {
        FtpError::UnexpectedResponse(suppaftp::types::Response::new(
            status,
            body.as_bytes().to_vec(),
        ))
    }

    #[test]
    fn test_join_remote_no_double_slash() {
        assert_eq!(join_remote("/", "a.txt"), "/a.txt");
        assert_eq!(join_remote("/pub", "a.txt"), "/pub/a.txt");
        assert_eq!(join_remote("/pub/", "a.txt"), "/pub/a.txt");
    }

    #[test]
    fn test_base_name() {
        assert_eq!(base_name("/pub/files/a.txt"), "a.txt");
        assert_eq!(base_name("/pub"), "pub");
        assert_eq!(base_name("/"), "/");
        assert_eq!(base_name("/dir/"), "dir");
    }

    #[test]
    fn test_parent_remote() {
        assert_eq!(parent_remote("/pub/files/a.txt"), "/pub/files");
        assert_eq!(parent_remote("/pub"), "/");
        assert_eq!(parent_remote("/pub/files/"), "/pub");
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote("name"), "/");
    }

    #[test]
    fn test_parse_list_line_posix() {
        // 代表的な unix ls -l 形式を解析できる。
        let line = "-rw-r--r--   1 owner group        1024 Jan 01 12:00 hello.txt";
        let file = parse_list_line(line).expect("posix line should parse");
        assert_eq!(file.name(), "hello.txt");
        assert!(file.is_file());
        assert_eq!(file.size(), 1024);

        let dir_line = "drwxr-xr-x   2 owner group        4096 Jan 01 12:00 subdir";
        let dir = parse_list_line(dir_line).expect("posix dir line should parse");
        assert_eq!(dir.name(), "subdir");
        assert!(dir.is_directory());
    }

    #[test]
    fn test_parse_list_line_rejects_garbage() {
        assert!(parse_list_line("not a valid listing line !!!").is_none());
    }

    const POSIX_FILE: &str = "-rw-r--r--   1 owner group        1024 Jan 01 12:00 a.txt";
    const POSIX_DIR: &str = "drwxr-xr-x   2 owner group        4096 Jan 01 12:00 subdir";
    const GARBAGE: &str = "not a valid listing line !!!";

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_stat_from_listing_finds_the_target_among_posix_lines() {
        let item = stat_from_listing(lines(&[POSIX_DIR, POSIX_FILE]), "/pub", "/pub/a.txt")
            .expect("target is listed");
        assert_eq!(item.name, "a.txt");
        assert_eq!(item.path, PathBuf::from("/pub/a.txt"));
        assert!(!item.is_dir());
        assert_eq!(item.size, 1024);
    }

    /// 一致行があれば、他の行が解析できなくても `Ok`（一致が優先）。
    #[test]
    fn test_stat_from_listing_finds_the_target_even_when_other_lines_are_unparsable() {
        let item = stat_from_listing(lines(&[GARBAGE, POSIX_FILE, GARBAGE]), "/pub", "/pub/a.txt")
            .expect("target is listed");
        assert_eq!(item.path, PathBuf::from("/pub/a.txt"));
    }

    /// 全行が解析でき名前が無いときだけ「確かに無い」（従来契約）。
    #[test]
    fn test_stat_from_listing_reports_not_found_only_when_every_line_parsed() {
        let err = stat_from_listing(lines(&[POSIX_DIR, POSIX_FILE]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(
            matches!(&err, AppError::PathNotFound(p) if p == "/pub/missing.txt"),
            "{err:?}"
        );
        assert!(!exists_from_lookup::<FileItem>(Err(err)).unwrap());
    }

    /// 解析できない行が 1 行でもあれば、名前が無くても「無い」に倒さない（#2162）。
    /// `PathNotFound` はタグ掃除の恒久削除の根拠なので、`exists_from_lookup` が `Err` のまま
    /// 上げることまで固定する。
    #[test]
    fn test_stat_from_listing_does_not_fold_unparsable_lines_into_not_found() {
        let err = stat_from_listing(lines(&[POSIX_DIR, GARBAGE]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        match &err {
            AppError::Io(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
                let msg = e.to_string();
                assert!(
                    msg.contains("/pub") && msg.contains("1 unparsable"),
                    "{msg}"
                );
            }
            other => panic!("expected Io, got {other:?}"),
        }
        assert!(exists_from_lookup::<FileItem>(Err(err)).is_err());
    }

    /// `ls -l` の先頭要約 `total N` と空行は、POSIX 行を伴う一覧では非エントリ行なので解析不能に
    /// 数えない。数えると busybox 系のサーバーで不在の stat が常に `Io` になり掃除が永久に効かない。
    #[test]
    fn test_stat_from_listing_ignores_ls_total_header_and_blank_lines() {
        let err = stat_from_listing(
            lines(&["total 3", "", "   ", POSIX_DIR, POSIX_FILE]),
            "/pub",
            "/pub/missing.txt",
        )
        .expect_err("target is not listed");
        assert!(matches!(err, AppError::PathNotFound(_)), "{err:?}");
    }

    /// 裸の名前だけを返すサーバーで `total 12` という実在ファイルが唯一の行のとき、要約行として
    /// 捨てて `PathNotFound` にしない（PR#2167 P2）。POSIX 行を伴わない `total N` は
    /// `ls -l` の空ディレクトリと区別できないので「分からない」。
    #[test]
    fn test_stat_from_listing_does_not_treat_a_lone_total_line_as_a_header() {
        for target in ["/pub/total 12", "/pub/missing.txt"] {
            let err = stat_from_listing(lines(&["total 12"]), "/pub", target)
                .expect_err("a bare name cannot be matched");
            assert!(matches!(err, AppError::Io(_)), "{target}: {err:?}");
            assert!(
                exists_from_lookup::<FileItem>(Err(err)).is_err(),
                "{target}"
            );
        }
    }

    /// 先頭以外の `total N` は要約行でなく解析不能行。
    #[test]
    fn test_stat_from_listing_counts_a_total_line_after_entries_as_unparsable() {
        let err = stat_from_listing(lines(&[POSIX_FILE, "total 12"]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
    }

    /// DOS 形式の行しか無い一覧の先頭 `total N` も要約行とは確定しない（`ls -l` の要約は
    /// POSIX 形式にしか付かない）。
    #[test]
    fn test_stat_from_listing_needs_a_posix_entry_to_accept_the_total_header() {
        let dos = "01-01-24  12:00PM                 1024 a.txt";
        assert!(parse_list_line(dos).is_some(), "fixture must parse as DOS");
        let err = stat_from_listing(lines(&["total 12", dos]), "/pub", "/pub/missing.txt")
            .expect_err("target is not listed");
        assert!(matches!(err, AppError::Io(_)), "{err:?}");
    }

    #[test]
    fn test_is_ls_total_header() {
        assert!(is_ls_total_header("total 12"));
        assert!(is_ls_total_header("  total 0  "));
        // 数字が続かなければ `total` で始まるファイル名かもしれないので除外しない。
        assert!(!is_ls_total_header("total"));
        assert!(!is_ls_total_header("total abc"));
        assert!(!is_ls_total_header("total 12 extra"));
        assert!(!is_ls_total_header(""));
        assert!(!is_ls_total_header(GARBAGE));
    }

    /// 筋書きモックの記録。接続ごとの命令列（受けた順）。
    type Commands = Arc<std::sync::Mutex<Vec<Vec<String>>>>;

    /// 筋書きモックの後始末。drop で accept ループを終わらせる。
    struct ScriptedServer {
        port: u16,
        commands: Commands,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl ScriptedServer {
        fn connections(&self) -> usize {
            self.commands.lock().unwrap().len()
        }

        fn commands_of(&self, connection: usize) -> Vec<String> {
            self.commands.lock().unwrap()[connection].clone()
        }
    }

    impl Drop for ScriptedServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// 1 接続ぶんの筋書き。名前に `broken` を含む STOR / RNTO / DELE には、完了応答の前に壊れた行
    /// `2x` を挟む。`aborted` を含む STOR は完全な `426` で失敗させる。
    fn serve_connection(socket: std::net::TcpStream, commands: Commands, index: usize) {
        use std::io::{BufRead, BufReader};
        let _ = socket.set_nonblocking(false);
        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
        let mut writer = socket.try_clone().unwrap();
        let mut reader = BufReader::new(socket);
        let mut data_listener: Option<std::net::TcpListener> = None;
        let _ = writer.write_all(b"220 ready\r\n");
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let text = line.trim_end().to_string();
            commands.lock().unwrap()[index].push(text.clone());
            let (verb, arg) = match text.split_once(' ') {
                Some((v, a)) => (v.to_ascii_uppercase(), a.to_string()),
                None => (text.to_ascii_uppercase(), String::new()),
            };
            let reply = match verb.as_str() {
                "USER" => "331 password\r\n".to_string(),
                "PASS" => "230 logged in\r\n".to_string(),
                "TYPE" => "200 ok\r\n".to_string(),
                "EPSV" => {
                    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let dport = listener.local_addr().unwrap().port();
                    data_listener = Some(listener);
                    format!("229 Entering Extended Passive Mode (|||{dport}|)\r\n")
                }
                "STOR" => {
                    let _ = writer.write_all(b"150 opening data connection\r\n");
                    if let Some(listener) = data_listener.take()
                        && let Ok((mut data, _)) = listener.accept()
                    {
                        let _ = data.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut sink = Vec::new();
                        let _ = data.read_to_end(&mut sink);
                    }
                    if arg.contains("broken") {
                        "2x\r\n226 ok\r\n".to_string()
                    } else if arg.contains("aborted") {
                        "426 aborted\r\n".to_string()
                    } else {
                        "226 ok\r\n".to_string()
                    }
                }
                "RNFR" => "350 ready\r\n".to_string(),
                "DELE" => {
                    if arg.contains("broken") {
                        "2x\r\n250 deleted\r\n".to_string()
                    } else {
                        "250 deleted\r\n".to_string()
                    }
                }
                "RNTO" => {
                    if arg.contains("broken") {
                        "2x\r\n250 ok\r\n".to_string()
                    } else {
                        "250 ok\r\n".to_string()
                    }
                }
                "MKD" => format!("257 \"{arg}\" created\r\n"),
                "QUIT" => {
                    let _ = writer.write_all(b"221 bye\r\n");
                    break;
                }
                _ => "200 ok\r\n".to_string(),
            };
            if writer.write_all(reply.as_bytes()).is_err() {
                break;
            }
        }
    }

    /// 接続を次々に受ける筋書きモックを起動する。
    fn scripted_server() -> ScriptedServer {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands: Commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let commands = commands.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut workers = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            let index = {
                                let mut guard = commands.lock().unwrap();
                                guard.push(Vec::new());
                                guard.len() - 1
                            };
                            let commands = commands.clone();
                            workers.push(std::thread::spawn(move || {
                                serve_connection(socket, commands, index)
                            }));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
                for worker in workers {
                    let _ = worker.join();
                }
            })
        };
        ScriptedServer {
            port,
            commands,
            stop,
            handle: Some(handle),
        }
    }

    fn mock_profile(port: u16) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "ftp".to_string(),
            host: "127.0.0.1".to_string(),
            port: Some(port),
            username: Some("tester".to_string()),
            path: None,
            domain: None,
            display_name: None,
            credential_kind: None,
        }
    }

    fn mock_credential() -> Credential {
        Credential::UsernamePassword {
            username: "tester".to_string(),
            domain: None,
            password: "secret".to_string(),
        }
    }

    fn mock_provider(dir: &Path) -> FtpProvider {
        FtpProvider::new(
            Arc::new(TrustedCertsStore::with_path(dir.join("certs.json"))),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
    }

    fn mock_pool(
        server: &ScriptedServer,
        dir: &Path,
    ) -> crate::infrastructure::connection_filesystem::ConnectionPool<FtpProvider> {
        crate::infrastructure::connection_filesystem::ConnectionPool::with_config(
            mock_provider(dir),
            mock_profile(server.port),
            Some(mock_credential()),
            Duration::from_secs(5),
            4,
        )
    }

    fn assert_io_kind(result: Result<impl std::fmt::Debug, AppError>, kind: std::io::ErrorKind) {
        match result {
            Err(AppError::Io(e)) => assert_eq!(e.kind(), kind),
            other => panic!("Io({kind:?}) を期待したが {other:?}"),
        }
    }

    /// 完了応答の前に壊れた行が来た `create_file` のセッションは、プールへ戻らない（#2908）。
    ///
    /// 落ちる条件: 壊れたセッションが戻り、次の MKD が前の `226` を読んで失敗する。
    #[test]
    fn broken_reply_to_create_file_does_not_return_the_session_to_the_pool() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.create_file(s, Path::new("/"), "broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("新しい接続の MKD は成功する");
        assert_eq!(server.connections(), 2);
    }

    /// 完了応答の前に壊れた行が来た RNTO のセッションも、プールへ戻らない（#2908）。
    ///
    /// 落ちる条件: 壊れたセッションが戻り、次の MKD が前の `250` を読んで失敗する。
    #[test]
    fn broken_reply_to_rename_does_not_return_the_session_to_the_pool() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.rename(s, Path::new("/a.txt"), "broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("新しい接続の MKD は成功する");
        assert_eq!(server.connections(), 2);
    }

    /// 完全な失敗応答（`426`）は同期を崩さないので、セッションは戻る（#2908）。
    ///
    /// 落ちる条件: `UnexpectedResponse` まで壊れた扱いにする（判定が広すぎて毎回再接続する）。
    #[test]
    fn complete_failure_reply_keeps_the_session() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let pool = mock_pool(&server, dir.path());
        let provider = mock_provider(dir.path());

        let result =
            pool.with_session_write(|s| provider.create_file(s, Path::new("/"), "aborted.txt"));
        assert!(result.is_err(), "426 は失敗として返る");
        pool.with_session_write(|s| provider.create_dir(s, Path::new("/d")))
            .expect("同じセッションの MKD は成功する");
        assert_eq!(server.connections(), 1);
    }

    /// 壊れたセッションには、以後のコマンドを送らない（#2908）。
    ///
    /// 落ちる条件: `run` が壊れたセッションでもコマンドを送る（サーバーの命令列に MKD が載る）。
    #[test]
    fn broken_session_sends_no_further_commands() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let provider = mock_provider(dir.path());
        let session = provider
            .connect(
                &mock_profile(server.port),
                Some(&mock_credential()),
                Duration::from_secs(5),
            )
            .expect("モックへ接続できる");

        let result = provider.create_file(&session, Path::new("/"), "broken.txt");
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        assert!(!provider.is_reusable(&session));
        let result = provider.create_dir(&session, Path::new("/d"));
        assert_io_kind(result, std::io::ErrorKind::NotConnected);
        assert!(
            !server.commands_of(0).iter().any(|c| c.starts_with("MKD")),
            "壊れたセッションへ MKD を送ってはならない: {:?}",
            server.commands_of(0)
        );
    }

    /// `DELE` が壊れた応答で失敗した削除は、ディレクトリとして LIST へ進まず元のエラーを返す（#2908）。
    ///
    /// 落ちる条件: `delete_recursive` が `DELE` の失敗を一律に「ディレクトリ」と読み、`run` の
    /// `NotConnected`（切断扱い）で元の原因を上書きする。
    #[test]
    fn broken_reply_to_dele_returns_the_original_error() {
        let server = scripted_server();
        let dir = tempfile::tempdir().unwrap();
        let provider = mock_provider(dir.path());
        let session = provider
            .connect(
                &mock_profile(server.port),
                Some(&mock_credential()),
                Duration::from_secs(5),
            )
            .expect("モックへ接続できる");

        let result = provider.delete_one(&session, Path::new("/broken.txt"));
        assert_io_kind(result, std::io::ErrorKind::InvalidData);
        assert!(!provider.is_reusable(&session));
        assert!(
            !server.commands_of(0).iter().any(|c| c.starts_with("LIST")),
            "壊れたセッションで LIST へ進んではならない: {:?}",
            server.commands_of(0)
        );
    }
}
