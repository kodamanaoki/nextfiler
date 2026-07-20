//! FTP / FTPS 接続の確立・認証・証明書 TOFU 検証・エラー写像（#871）。
//!
//! suppaftp の**同期** `RustlsFtpStream` でホストへ接続し、`ftps://` のときは
//! `into_secure`（Explicit AUTH TLS）で TLS へ昇格する。TLS のサーバー証明書は公的 CA
//! チェーン検証ではなく、[`TrustedCertsStore`] による**指紋 TOFU**
//! （[`super::cert_trust`]）で検証する（自己署名・社内 CA サーバーにも繋ぐため）。
//!
//! `RustlsFtpStream` は `into_secure` を呼ばなければ内部の `DataStream::Tcp`（平文ソケット）で
//! 動くため、平文 FTP と FTPS を**単一の Session 型**で扱える（enum 分岐が不要）。
//!
//! すべて同期のため、[`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
//! 契約へそのまま橋渡しでき、SFTP（russh）のような tokio ランタイムは不要。

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use crate::infrastructure::ftp_filesystem::cert_trust::{
    CapturedCert, CertStatus, TrustedCertsStore, fingerprint_of_der,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use suppaftp::types::{FileType as FtpFileType, Response};
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status};

/// 証明書検証ポリシー。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CertMode {
    /// 記録済みかつ一致する証明書のみ受理する（通常接続）。
    Strict,
    /// どの証明書も受理し、提示証明書と評価結果を捕捉するだけにする（TOFU プローブ）。
    CaptureOnly,
}

/// 確立済みの FTP / FTPS セッション（1 本の制御接続）。
///
/// [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) が保持し、
/// 単位操作へ `&Session` として貸し出す。suppaftp の各コマンドは `&mut self` を要するが、
/// [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) の契約は
/// `&Session` を渡すため、[`RefCell`] の内部可変性で `&mut` を取り出す（プールは 1 セッションを
/// 同時に 1 スレッド・1 操作しか貸さないため、実行時借用は決して衝突しない）。`RefCell` は
/// `!Sync` だが、セッションは常に単一スレッドが専有するため問題ない（`Send` は満たす）。
pub struct FtpSession {
    /// suppaftp の制御ストリーム。単位操作・転送はここへ委譲する。
    ftp: std::cell::RefCell<RustlsFtpStream>,
}

impl FtpSession {
    /// 制御ストリームを可変借用してクロージャを実行する（単位操作の共通経路）。
    ///
    /// プールの排他保証により実行時借用は衝突しないが、万一の再入（同一スレッドでの二重借用）は
    /// [`RefCell`] が panic で検出する（データ競合より安全側に倒す）。
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut RustlsFtpStream) -> R) -> R {
        f(&mut self.ftp.borrow_mut())
    }
}

/// ring を crypto backend にした共有 CryptoProvider を返す（TLS 署名検証に使う）。
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// 指紋 TOFU でサーバー証明書を検証する rustls の [`ServerCertVerifier`]。
///
/// 公的 CA チェーンやホスト名は検証せず（TOFU がそれを置き換える）、リーフ証明書の SHA256
/// 指紋を [`TrustedCertsStore`] と照合する。ハンドシェイク署名（サーバーが秘密鍵を保持する
/// 証明）は crypto provider の既定アルゴリズムで検証し、なりすましを防ぐ。
#[derive(Debug)]
struct TofuCertVerifier {
    store: Arc<TrustedCertsStore>,
    host: String,
    port: u16,
    mode: CertMode,
    /// 検証中に捕捉した提示証明書と評価結果（接続後に呼び出し側が参照する）。
    captured: Arc<Mutex<Option<CapturedCert>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for TofuCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_of_der(end_entity.as_ref());
        let status = self.store.evaluate(&self.host, self.port, &fingerprint);
        *self.captured.lock().unwrap() = Some(CapturedCert {
            fingerprint,
            status: status.clone(),
        });
        match self.mode {
            // TOFU プローブはどの証明書も受理して指紋を捕捉するだけ。
            CertMode::CaptureOnly => Ok(ServerCertVerified::assertion()),
            CertMode::Strict => match status {
                CertStatus::Match => Ok(ServerCertVerified::assertion()),
                CertStatus::New => Err(rustls::Error::General(
                    "unknown FTPS server certificate (not yet trusted)".to_string(),
                )),
                CertStatus::Mismatch { .. } => Err(rustls::Error::General(
                    "FTPS server certificate mismatch (possible man-in-the-middle)".to_string(),
                )),
            },
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// TOFU 検証器を組み込んだ rustls `ClientConfig` を構築する。
fn build_tls_config(verifier: Arc<TofuCertVerifier>) -> Arc<ClientConfig> {
    let provider = verifier.provider.clone();
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring provider supports safe default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Arc::new(config)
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

    let captured = Arc::new(Mutex::new(None));
    if secure {
        let verifier = Arc::new(TofuCertVerifier {
            store: trusted_certs,
            host: host.to_string(),
            port,
            mode: cert_mode,
            captured: captured.clone(),
            provider: ring_provider(),
        });
        let connector = RustlsConnector::from(build_tls_config(verifier));
        // AUTH TLS → TLS ハンドシェイク（ここで verify_server_cert が呼ばれ指紋を捕捉）→ PBSZ/PROT。
        ftp = ftp.into_secure(connector, host).map_err(map_ftp_error)?;
    }

    if authenticate_after {
        authenticate(&mut ftp, user, credential)?;
        // 常にバイナリ転送（テキスト変換で壊さない）。
        ftp.transfer_type(FtpFileType::Binary)
            .map_err(map_ftp_error)?;
    }

    let cap = captured.lock().unwrap().clone();
    Ok((
        FtpSession {
            ftp: std::cell::RefCell::new(ftp),
        },
        cap,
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
    session.with(|ftp| {
        let _ = ftp.quit();
    });
    captured.ok_or_else(|| {
        AppError::InternalError("FTPS server certificate was not captured during handshake".into())
    })
}

/// ユーザー名／パスワードでログインする。資格情報が `None`（またはユーザー空）のときは匿名接続を
/// 試みる（`anonymous` / メールアドレス風パスワード）。SFTP と異なり秘密鍵・OAuth は非対応。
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
        Some(Credential::PrivateKey { .. }) | Some(Credential::Oauth(_)) => {
            return Err(AppError::AuthenticationError(
                "FTP requires a username/password or anonymous login".to_string(),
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
            AppError::AuthenticationError(format!("FTPS TLS error: {msg}"))
        }
        FtpError::UnexpectedResponse(resp) => map_response(resp),
        FtpError::BadResponse => AppError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            "invalid FTP response syntax",
        )),
        FtpError::InvalidAddress(e) => AppError::InvalidPath(e.to_string()),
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
        // 判別できないため、サーバーの応答文（英語慣用句）から推定して振り分ける。判別できなければ
        // 最頻の「存在しない」に倒す。
        Status::FileUnavailable => classify_550(body),
        // 530: 未ログイン（認証失敗）。
        Status::NotLoggedIn => AppError::AuthenticationError(body),
        other => AppError::Io(std::io::Error::other(format!(
            "FTP error ({other:?}): {body}"
        ))),
    }
}

/// 550 応答の本文から [`AppError`] 種別を推定する。応答文はサーバー依存だが、権限不足・既存の
/// 慣用句は概ね共通のため、それらを拾って残りを [`AppError::PathNotFound`] にフォールバックする。
///
/// **ベストエフォート**。部分文字列判定のため、ファイル名由来の誤分類（例:
/// `nonexistent.dat not found` が `exist` に一致）は起こり得るが、影響はエラー種別（表示メッセージ）
/// のみで挙動は変わらない。厳密化するなら操作文脈（MKD か DELE か等）を渡して分類する。
fn classify_550(body: String) -> AppError {
    let lower = body.to_ascii_lowercase();
    if lower.contains("permission") || lower.contains("denied") || lower.contains("not allowed") {
        AppError::PermissionDenied(body)
    } else if lower.contains("exist") && !lower.contains("no such") && !lower.contains("not exist")
    {
        // 「already exists」「directory exists」等（MKD の重複）。「does not exist」等は除外する。
        AppError::AlreadyExists(body)
    } else {
        AppError::PathNotFound(body)
    }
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
        assert!(matches!(
            classify_550("File does not exist".to_string()),
            AppError::PathNotFound(_)
        ));
        assert!(matches!(
            classify_550("550 No such file or directory".to_string()),
            AppError::PathNotFound(_)
        ));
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

    #[test]
    fn test_ring_provider_supports_default_versions() {
        // build_tls_config が期待する「ring provider が安全既定バージョンを持つ」不変条件。
        let verifier = Arc::new(TofuCertVerifier {
            store: Arc::new(TrustedCertsStore::with_path(
                std::env::temp_dir().join("nextfiler_ftp_certs_test_never_written.json"),
            )),
            host: "h".to_string(),
            port: 21,
            mode: CertMode::CaptureOnly,
            captured: Arc::new(Mutex::new(None)),
            provider: ring_provider(),
        });
        // パニックせず構築できること（署名スキームも空でない）。
        assert!(!verifier.supported_verify_schemes().is_empty());
        let _config = build_tls_config(verifier);
    }
}
