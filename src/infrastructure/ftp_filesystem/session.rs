//! FTP / FTPS 接続の確立・認証・証明書 TOFU 検証・エラー写像（#871）。
//!
//! suppaftp の**同期** `RustlsFtpStream` でホストへ接続し、`ftps://` のときは
//! `into_secure`（Explicit AUTH TLS）で TLS へ昇格する。TLS のサーバー証明書は公的 CA
//! チェーン検証ではなく、[`TrustedCertsStore`] による**指紋 TOFU**
//! （[`crate::infrastructure::cert_tofu`]）で検証する（自己署名・社内 CA サーバーにも繋ぐため）。
//!
//! `RustlsFtpStream` は `into_secure` を呼ばなければ内部の `DataStream::Tcp`（平文ソケット）で
//! 動くため、平文 FTP と FTPS を**単一の Session 型**で扱える（enum 分岐が不要）。
//!
//! すべて同期のため、[`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
//! 契約へそのまま橋渡しでき、SFTP（russh）のような tokio ランタイムは不要。

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, build_tofu_tls_config,
};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;
use suppaftp::types::{FileType as FtpFileType, Response};
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status};

/// 確立済みの FTP / FTPS セッション（1 本の制御接続）。
///
/// [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) が保持し、
/// 単位操作へ `&Session` として貸し出す。suppaftp の各コマンドは `&mut self` を要するが、
/// [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) の契約は
/// `&Session` を渡すため、[`RefCell`] の内部可変性で `&mut` を取り出す（プールは 1 セッションを
/// 同時に 1 スレッド・1 操作しか貸さないため、実行時借用は決して衝突しない）。`RefCell` は
/// `!Sync` だが、セッションは常に単一スレッドが専有するため問題ない（`Send` は満たす）。
///
/// 応答を途中まで読んで止まった失敗のあとは、制御接続の応答の同期がずれる（読み残しが次の
/// コマンドの応答として読まれる）。そこで [`run`](Self::run) がそのような失敗を「壊れた」と記録し、
/// プールへ戻さない（#2908）。
pub struct FtpSession {
    /// suppaftp の制御ストリーム。単位操作・転送はここへ委譲する。
    ftp: std::cell::RefCell<RustlsFtpStream>,
    /// 応答を途中まで読んで止まった失敗の記録。立ったらコマンドを送らず、プールへも戻さない。
    broken: std::cell::Cell<bool>,
}

impl FtpSession {
    /// 制御ストリームを可変借用してクロージャを実行する。
    ///
    /// プールの排他保証により実行時借用は衝突しないが、万一の再入（同一スレッドでの二重借用）は
    /// [`RefCell`] が panic で検出する（データ競合より安全側に倒す）。
    ///
    /// **このモジュールの外へは出さない**（#2908）。外からコマンドを送る経路は [`run`](Self::run)
    /// だけにして、壊れたセッションの記録を素通りする道を型で塞ぐ。ソケットに直接触る用途は
    /// [`quit`](Self::quit) と [`shutdown_control`](Self::shutdown_control) に分けてある。
    fn with<R>(&self, f: impl FnOnce(&mut RustlsFtpStream) -> R) -> R {
        f(&mut self.ftp.borrow_mut())
    }

    /// 制御接続へコマンドを送る単位操作の共通経路（#2908）。
    ///
    /// 壊れたと記録済みなら `f` を呼ばず（コマンドを送らず）`NotConnected` を返す。`NotConnected` は
    /// 切断種別なので、プールはそのセッションを捨てる（読み取り操作なら新しい接続で 1 回だけ
    /// 再試行する）。複数のコマンドを送る操作が途中で壊れたとき、残りのコマンドがずれた応答を
    /// 読み進めないための関門。
    ///
    /// `f` が失敗したとき、[`FtpError::UnexpectedResponse`] **以外**なら壊れたと記録する。
    /// `UnexpectedResponse`（`426` など）は完全な 1 応答を読み終えているので同期は保たれる。
    /// それ以外（`BadResponse`・`ConnectionError`・`SecureError` など）は応答を途中まで読んで
    /// 止まった可能性があるか、状態が分からないので、安全側に倒して壊れたとみなす。
    pub(crate) fn run<R>(
        &self,
        f: impl FnOnce(&mut RustlsFtpStream) -> suppaftp::FtpResult<R>,
    ) -> suppaftp::FtpResult<R> {
        if self.broken.get() {
            return Err(FtpError::ConnectionError(std::io::Error::new(
                ErrorKind::NotConnected,
                "FTP control connection is out of sync",
            )));
        }
        let result = self.with(f);
        if let Err(e) = &result
            && !matches!(e, FtpError::UnexpectedResponse(_))
        {
            self.broken.set(true);
        }
        result
    }

    /// 応答の同期がずれたと記録されているか（プールが返却前に確かめる）。
    pub(crate) fn is_broken(&self) -> bool {
        self.broken.get()
    }

    /// `QUIT` を送って制御接続を閉じる（best-effort。結果は見ない）。使い捨てのセッション
    /// （資格情報の事前検証・証明書のプローブ）を閉じるときだけ使う。
    pub(crate) fn quit(&self) {
        self.with(|ftp| {
            let _ = ftp.quit();
        });
    }

    /// 制御ソケットを両方向とも `shutdown` する（中途の転送を捨てるとき。応答待ちを即座に失敗させる）。
    pub(crate) fn shutdown_control(&self) {
        self.with(|ftp| {
            let _ = ftp.get_ref().shutdown(std::net::Shutdown::Both);
        });
    }
}

/// `host:port` を最初の [`SocketAddr`] へ解決する。DNS 失敗は [`AppError::Io`] にする。
fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, AppError> {
    (host, port)
        .to_socket_addrs()
        .map_err(AppError::Io)?
        .next()
        .ok_or_else(|| {
            AppError::Io(std::io::Error::new(
                ErrorKind::NotFound,
                format!("could not resolve host: {host}:{port}"),
            ))
        })
}

/// タイムアウト付きの制御用 TCP ソケットを開く（接続確立＋各操作の read/write 上限を設定）。
fn open_control_socket(
    host: &str,
    port: u16,
    connect_timeout: Duration,
    op_timeout: Duration,
) -> Result<TcpStream, AppError> {
    let addr = resolve_addr(host, port)?;
    let tcp = TcpStream::connect_timeout(&addr, connect_timeout).map_err(AppError::Io)?;
    // 無応答サーバーでのハングを防ぐため、制御チャネルの read/write に上限を設ける。
    let _ = tcp.set_read_timeout(Some(op_timeout));
    let _ = tcp.set_write_timeout(Some(op_timeout));
    Ok(tcp)
}

/// パッシブデータ接続にも同じタイムアウトを設定する `passive_stream_builder` を作る。
fn passive_builder(
    connect_timeout: Duration,
    op_timeout: Duration,
) -> impl Fn(SocketAddr) -> suppaftp::FtpResult<TcpStream> + Send + Sync + 'static {
    move |addr: SocketAddr| {
        let tcp = TcpStream::connect_timeout(&addr, connect_timeout)
            .map_err(FtpError::ConnectionError)?;
        let _ = tcp.set_read_timeout(Some(op_timeout));
        let _ = tcp.set_write_timeout(Some(op_timeout));
        Ok(tcp)
    }
}

/// ホストへ接続し、`ftps://` なら TLS 昇格（証明書 TOFU 検証）と認証まで行う。
///
/// `cert_mode` が [`CertMode::CaptureOnly`] のときは証明書を受理して指紋だけ捕捉する
/// （TOFU プローブ用。認証も行わないよう `authenticate=false` を渡すこと）。戻り値の
/// [`CapturedCert`] は `secure` のときのみ `Some`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn establish(
    host: &str,
    port: u16,
    user: &str,
    credential: Option<&Credential>,
    secure: bool,
    trusted_certs: Arc<TrustedCertsStore>,
    connect_timeout: Duration,
    op_timeout: Duration,
    cert_mode: CertMode,
    authenticate_after: bool,
) -> Result<(FtpSession, Option<CapturedCert>), AppError> {
    let tcp = open_control_socket(host, port, connect_timeout, op_timeout)?;
    // connect_with_stream は 220 ウェルカムを読む。
    let mut ftp = RustlsFtpStream::connect_with_stream(tcp).map_err(map_ftp_error)?;
    // EPSV（拡張パッシブ）を既定にする。単一ポート・IPv6 対応で、多くのモダンサーバーが
    // PASV より EPSV を正しく扱う（NAT 越えも安定）。
    ftp.set_mode(Mode::ExtendedPassive);
    ftp = ftp.passive_stream_builder(passive_builder(connect_timeout, op_timeout));

    let mut captured = None;
    if secure {
        // OS の信頼判定（#1035）は要らない: FTPS の URL を外部アプリへ引き渡す経路が無く、
        // 判定はハンドシェイクごとのチェーン構築ぶんだけ費用がかかる。
        let (tls_config, captured_cell) =
            build_tofu_tls_config(trusted_certs, host, port, cert_mode, None);
        let connector = RustlsConnector::from(tls_config);
        // AUTH TLS → TLS ハンドシェイク（ここで verify_server_cert が呼ばれ指紋を捕捉）→ PBSZ/PROT。
        ftp = ftp.into_secure(connector, host).map_err(map_ftp_error)?;
        captured = captured_cell.lock().unwrap().clone();
    }

    if authenticate_after {
        authenticate(&mut ftp, user, credential)?;
        // 常にバイナリ転送（テキスト変換で壊さない）。
        ftp.transfer_type(FtpFileType::Binary)
            .map_err(map_ftp_error)?;
    }

    Ok((
        FtpSession {
            ftp: std::cell::RefCell::new(ftp),
            broken: std::cell::Cell::new(false),
        },
        captured,
    ))
}

/// TOFU プローブ: FTPS の TLS ハンドシェイクだけ行いサーバー証明書の指紋を捕捉して切断する。
///
/// 認証前に呼べる（TLS 昇格は login より前）。UI の TOFU ダイアログが評価結果
/// （未知／一致／不一致）に応じて受理を確認し、受理なら記録してから通常接続する。
pub(crate) fn probe_cert(
    host: &str,
    port: u16,
    trusted_certs: Arc<TrustedCertsStore>,
    connect_timeout: Duration,
    op_timeout: Duration,
) -> Result<CapturedCert, AppError> {
    let (session, captured) = establish(
        host,
        port,
        "",
        None,
        true,
        trusted_certs,
        connect_timeout,
        op_timeout,
        CertMode::CaptureOnly,
        false,
    )?;
    // プローブは証明書取得だけが目的。制御接続を明示的に閉じる（best-effort）。
    session.quit();
    captured.ok_or_else(|| {
        AppError::InternalError("FTPS server certificate was not captured during handshake".into())
    })
}

/// ユーザー名／パスワードでログインする。資格情報が `None` のときは匿名接続を試みる（パスワードは
/// メールアドレス風の `anonymous@nextfiler`、ユーザー名はプロファイルの値で、空なら `anonymous`）。
/// SFTP と異なり秘密鍵・OAuth は非対応。
fn authenticate(
    ftp: &mut RustlsFtpStream,
    profile_user: &str,
    credential: Option<&Credential>,
) -> Result<(), AppError> {
    let (user, password) = match credential {
        Some(Credential::UsernamePassword {
            username, password, ..
        }) => {
            // プロファイル（URL）のユーザーを優先し、空なら資格情報側を使う。
            let user = if !profile_user.is_empty() {
                profile_user.to_string()
            } else {
                username.clone()
            };
            (user, password.clone())
        }
        None => {
            // 匿名接続。慣例に従い user=anonymous、パスワードはメールアドレス風の任意文字列。
            let user = if profile_user.is_empty() {
                "anonymous".to_string()
            } else {
                profile_user.to_string()
            };
            (user, "anonymous@nextfiler".to_string())
        }
        Some(Credential::PrivateKey { .. })
        | Some(Credential::SshAgent { .. })
        | Some(Credential::AccessKey { .. })
        | Some(Credential::ApiToken { .. })
        | Some(Credential::MegaSession { .. })
        | Some(Credential::Oauth(_)) => {
            return Err(AppError::AuthenticationError(
                "FTP requires a username/password or anonymous login"
                    .to_string()
                    .into(),
            ));
        }
    };
    ftp.login(&user, &password).map_err(map_ftp_error)
}

/// suppaftp の [`FtpError`] を [`AppError`] へ写像する。ソケット断は [`AppError::Io`] の切断系
/// [`ErrorKind`] を保ったまま返し、プールの自動再接続（`is_disconnect_io_error`）を効かせる。
pub(crate) fn map_ftp_error(error: FtpError) -> AppError {
    match error {
        // 下層ソケットのエラーはそのまま（ErrorKind を保持）。
        FtpError::ConnectionError(io) => AppError::Io(io),
        // TLS エラー（証明書 TOFU 拒否を含む）は認証系として明示する。
        FtpError::SecureError(msg) => {
            AppError::AuthenticationError(format!("FTPS TLS error: {msg}").into())
        }
        FtpError::UnexpectedResponse(resp) => map_response(resp),
        FtpError::BadResponse => AppError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            "invalid FTP response syntax",
        )),
        FtpError::InvalidAddress(e) => AppError::InvalidPath(e.to_string().into()),
        FtpError::DataConnectionAlreadyOpen => {
            AppError::Io(std::io::Error::other("FTP data connection already open"))
        }
    }
}

/// FTP のレスポンスコードを [`AppError`] 種別へ対応させる。
fn map_response(resp: Response) -> AppError {
    let body = String::from_utf8_lossy(&resp.body).trim().to_string();
    match resp.status {
        // 550 は「存在しない」以外に権限不足・MKD の『既に存在』もカバーする。単一コードでは
        // 判別できないため、サーバーの応答文（英語慣用句）から推定して振り分ける。判別できない
        // ものは「存在しない」に倒さず `Io` のまま（#2139）。
        Status::FileUnavailable => classify_550(body),
        // 530: 未ログイン（認証失敗）。
        Status::NotLoggedIn => AppError::AuthenticationError(body.into()),
        other => AppError::Io(std::io::Error::other(format!(
            "FTP error ({other:?}): {body}"
        ))),
    }
}

/// 550 応答の本文から [`AppError`] 種別を推定する。応答文はサーバー依存だが、権限不足・既存・
/// 不在の慣用句は概ね共通のため、それらを拾う。**どれにも一致しない 550 は
/// [`AppError::Io`] のまま**（#2139）。
///
/// かつては残りを [`AppError::PathNotFound`] にフォールバックしていたが、`PathNotFound` は
/// `try_exists` が `Ok(false)`＝「確かに無い」に写す唯一の種別になり、タグ掃除の恒久削除の
/// 根拠になる。非英語の応答文を返すサーバーの権限拒否まで「無い」に倒すと、実在する
/// `ftp://` のキーが掃除される。判別できないものは「分からない」として残す側に倒す。
///
/// **ベストエフォート**。部分文字列判定のため、ファイル名由来の誤分類（例:
/// `nonexistent.dat not found` が `exist` に一致）は起こり得る。厳密化するなら操作文脈
/// （MKD か DELE か等）を渡して分類する。
fn classify_550(body: String) -> AppError {
    let lower = body.to_ascii_lowercase();
    if lower.contains("permission") || lower.contains("denied") || lower.contains("not allowed") {
        AppError::PermissionDenied(body)
    } else if is_not_found_idiom(&lower) {
        AppError::PathNotFound(body)
    } else if lower.contains("exist") {
        // 「already exists」「directory exists」等（MKD の重複）。「does not exist」等は
        // 上の不在の慣用句で先に拾っている。
        AppError::AlreadyExists(body)
    } else {
        AppError::Io(std::io::Error::other(format!("FTP error (550): {body}")))
    }
}

/// 550 の本文が「無い」を言っているか（英語慣用句）。
fn is_not_found_idiom(lower: &str) -> bool {
    lower.contains("no such")
        || lower.contains("not exist")
        || lower.contains("not found")
        || lower.contains("cannot find")
        || lower.contains("can't find")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_map_response_550_is_path_not_found() {
        let resp = Response::new(Status::FileUnavailable, b"No such file".to_vec());
        assert!(matches!(map_response(resp), AppError::PathNotFound(_)));
    }

    #[test]
    fn test_classify_550_permission_denied() {
        assert!(matches!(
            classify_550("Permission denied".to_string()),
            AppError::PermissionDenied(_)
        ));
        assert!(matches!(
            classify_550("Access is not allowed".to_string()),
            AppError::PermissionDenied(_)
        ));
    }

    #[test]
    fn test_classify_550_already_exists() {
        assert!(matches!(
            classify_550("Directory already exists".to_string()),
            AppError::AlreadyExists(_)
        ));
    }

    #[test]
    fn test_classify_550_not_exist_is_path_not_found() {
        // 「does not exist」「no such file」は AlreadyExists ではなく PathNotFound。
        for body in [
            "File does not exist",
            "550 No such file or directory",
            "550 /pub/x.txt: Not found",
            "550 The system cannot find the file specified.",
        ] {
            assert!(
                matches!(classify_550(body.to_string()), AppError::PathNotFound(_)),
                "{body}"
            );
        }
    }

    /// 不在・権限・既存のどの慣用句にも一致しない 550 は `PathNotFound` に倒さない（#2139）。
    /// 倒すと `try_exists` が `Ok(false)`＝「確かに無い」に写し、非英語サーバーの権限拒否で
    /// 実在する `ftp://` のキーがタグ掃除に数えられる。
    #[test]
    fn test_classify_550_ambiguous_is_not_path_not_found() {
        for body in [
            "550 Zugriff verweigert.",
            "550 操作に失敗しました。",
            "550 Requested action not taken.",
            "",
        ] {
            let err = classify_550(body.to_string());
            assert!(matches!(err, AppError::Io(_)), "{body:?} → {err:?}");
        }
    }

    #[test]
    fn test_map_response_530_is_auth_error() {
        let resp = Response::new(Status::NotLoggedIn, b"Login incorrect".to_vec());
        assert!(matches!(
            map_response(resp),
            AppError::AuthenticationError(_)
        ));
    }

    #[test]
    fn test_map_ftp_error_connection_preserves_kind() {
        // 切断系 ErrorKind を保って Io へ写像し、プールの自動再接続を効かせる。
        let io = std::io::Error::new(ErrorKind::ConnectionReset, "reset");
        let mapped = map_ftp_error(FtpError::ConnectionError(io));
        match mapped {
            AppError::Io(e) => assert_eq!(e.kind(), ErrorKind::ConnectionReset),
            other => panic!("expected Io, got {other:?}"),
        }
    }

    #[test]
    fn test_map_ftp_error_secure_is_auth_error() {
        // 証明書 TOFU 拒否（SecureError）は認証エラーとして提示する。
        let mapped = map_ftp_error(FtpError::SecureError("cert rejected".to_string()));
        assert!(matches!(mapped, AppError::AuthenticationError(_)));
    }
}
