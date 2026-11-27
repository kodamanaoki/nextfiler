//! FTP / FTPS connection setup, authentication, certificate TOFU verification and error mapping
//! (#871).
//!
//! Connects to the host with the **synchronous** `RustlsFtpStream` of suppaftp, and upgrades to TLS
//! with `into_secure` (Explicit AUTH TLS) for `ftps://`. The TLS server certificate is verified not
//! by public CA chain validation but by the **fingerprint TOFU** of [`TrustedCertsStore`]
//! ([`crate::infrastructure::cert_tofu`]) (so that self-signed and in-house CA servers can be
//! reached too).
//!
//! Unless `into_secure` is called, `RustlsFtpStream` works over the internal `DataStream::Tcp`
//! (plain socket), so plain FTP and FTPS are handled by a **single Session type** (no enum
//! branching is needed).
//!
//! Everything is synchronous, so it bridges to the
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) contract as is,
//! and no tokio runtime like SFTP's (russh) is needed.

use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::cert_tofu::platform_trust::WindowsChainVerifier;
use crate::infrastructure::cert_tofu::{
    CapturedCert, CertMode, TrustedCertsStore, build_tofu_tls_config,
};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;
use suppaftp::types::{FileType as FtpFileType, Response};
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status};

/// An established FTP / FTPS session (one control connection).
///
/// Held by the [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool)
/// and lent to unit operations as `&Session`. Each suppaftp command needs `&mut self`, but the
/// contract of [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
/// passes `&Session`, so the `&mut` is taken out through the interior mutability of [`RefCell`]
/// (the pool lends one session to only one thread and one operation at a time, so the runtime
/// borrows never collide). `RefCell` is `!Sync`, but a session is always occupied by a single
/// thread, so this is fine (`Send` is satisfied).
///
/// After a failure that stopped partway through reading a reply, the reply synchronization of the
/// control connection goes out of step (the unread remainder is read as the reply to the next
/// command). So [`run`](Self::run) records such a failure as "broken" and does not return the
/// session to the pool (#2908).
pub struct FtpSession {
    /// The control stream of suppaftp. Unit operations and transfers delegate to it.
    ftp: std::cell::RefCell<RustlsFtpStream>,
    /// Record of a failure that stopped partway through reading a reply. Once set, no command is
    /// sent and the session is not returned to the pool.
    broken: std::cell::Cell<bool>,
}

impl FtpSession {
    /// Mutably borrows the control stream and runs the closure.
    ///
    /// The pool's exclusivity guarantee means runtime borrows do not collide, but on the off chance
    /// of re-entry (a double borrow on the same thread) [`RefCell`] detects it with a panic
    /// (falling to the safe side rather than a data race).
    ///
    /// **Not exposed outside this module** (#2908). The only route to send commands from outside is
    /// [`run`](Self::run), so the type closes the path that would bypass the broken-session record.
    /// The uses that touch the socket directly are split into [`quit`](Self::quit) and
    /// [`shutdown_control`](Self::shutdown_control).
    fn with<R>(&self, f: impl FnOnce(&mut RustlsFtpStream) -> R) -> R {
        f(&mut self.ftp.borrow_mut())
    }

    /// The common route for unit operations that send commands to the control connection (#2908).
    ///
    /// If already recorded as broken, it does not call `f` (sends no command) and returns
    /// `NotConnected`. `NotConnected` is a disconnect kind, so the pool discards that session (for
    /// a read operation it retries only once on a new connection). A gate so that, when an
    /// operation that sends several commands breaks partway, the remaining commands do not read
    /// along on out-of-step replies.
    ///
    /// When `f` fails, anything **other than** [`FtpError::UnexpectedResponse`] is recorded as
    /// broken. `UnexpectedResponse` (`426` etc.) has finished reading one complete reply, so the
    /// synchronization is kept. Anything else (`BadResponse`, `ConnectionError`, `SecureError`,
    /// etc.) may have stopped partway through reading a reply, or the state is unknown, so it falls
    /// to the safe side and is regarded as broken.
    pub(crate) fn run<R>(
        &self,
        f: impl FnOnce(&mut RustlsFtpStream) -> suppaftp::FtpResult<R>,
    ) -> suppaftp::FtpResult<R> {
        if self.broken.get() {
            return Err(FtpError::ConnectionError(
                ErrorDetail::with_diagnostic(
                    "error-detail-connection-failed",
                    "FTP control connection is out of sync",
                )
                .into_io(ErrorKind::NotConnected),
            ));
        }
        let result = self.with(f);
        if let Err(e) = &result
            && !matches!(e, FtpError::UnexpectedResponse(_))
        {
            self.broken.set(true);
        }
        result
    }

    /// Whether the reply synchronization is recorded as out of step (the pool checks it before
    /// taking a session back).
    pub(crate) fn is_broken(&self) -> bool {
        self.broken.get()
    }

    /// Sends `QUIT` and closes the control connection (best-effort; the result is not looked at).
    /// Used only when closing throwaway sessions (pre-verification of credentials, certificate
    /// probes).
    pub(crate) fn quit(&self) {
        self.with(|ftp| {
            let _ = ftp.quit();
        });
    }

    /// `shutdown`s the control socket in both directions (when discarding a transfer midway; makes
    /// a wait for a reply fail immediately).
    pub(crate) fn shutdown_control(&self) {
        self.with(|ftp| {
            let _ = ftp.get_ref().shutdown(std::net::Shutdown::Both);
        });
    }
}

/// Resolves `host:port` to the first [`SocketAddr`]. A DNS failure becomes [`AppError::Io`].
fn resolve_addr(host: &str, port: u16) -> Result<SocketAddr, AppError> {
    (host, port)
        .to_socket_addrs()
        .map_err(AppError::Io)?
        .next()
        .ok_or_else(|| {
            AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-host-not-resolved",
                    vec![("host", format!("{host}:{port}"))],
                )
                .into_io(ErrorKind::NotFound),
            )
        })
}

/// Opens a TCP socket for control with timeouts (sets the connection establishment limit plus the
/// read/write limit of each operation).
fn open_control_socket(
    host: &str,
    port: u16,
    connect_timeout: Duration,
    op_timeout: Duration,
) -> Result<TcpStream, AppError> {
    let addr = resolve_addr(host, port)?;
    let tcp = TcpStream::connect_timeout(&addr, connect_timeout).map_err(AppError::Io)?;
    // To prevent a hang on an unresponsive server, put a limit on read/write of the control
    // channel.
    let _ = tcp.set_read_timeout(Some(op_timeout));
    let _ = tcp.set_write_timeout(Some(op_timeout));
    Ok(tcp)
}

/// Builds a `passive_stream_builder` that sets the same timeouts on passive data connections too.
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

/// Connects to the host and, for `ftps://`, goes as far as the TLS upgrade (certificate TOFU
/// verification) and authentication.
///
/// When `cert_mode` is [`CertMode::CaptureOnly`], it accepts the certificate and only captures the
/// fingerprint (for the TOFU probe; pass `authenticate=false` so that it does not authenticate
/// either). The returned [`CapturedCert`] is `Some` only when `secure`.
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
    // connect_with_stream reads the 220 welcome.
    let mut ftp = RustlsFtpStream::connect_with_stream(tcp).map_err(map_ftp_error)?;
    // Make EPSV (extended passive) the default. It uses a single port and supports IPv6, and many
    // modern servers handle EPSV more correctly than PASV (also stable across NAT).
    ftp.set_mode(Mode::ExtendedPassive);
    ftp = ftp.passive_stream_builder(passive_builder(connect_timeout, op_timeout));

    let mut captured = None;
    if secure {
        // A certificate Windows can verify is accepted without a prompt (#3223). The per-data-
        // connection decision is remembered per leaf by the verifier.
        let (tls_config, captured_cell) = build_tofu_tls_config(
            trusted_certs,
            host,
            port,
            cert_mode,
            Some(Arc::new(WindowsChainVerifier)),
        );
        let connector = RustlsConnector::from(tls_config);
        // AUTH TLS → TLS handshake (verify_server_cert is called here and captures the fingerprint)
        // → PBSZ/PROT.
        ftp = ftp.into_secure(connector, host).map_err(map_ftp_error)?;
        captured = captured_cell.lock().unwrap().clone();
    }

    if authenticate_after {
        authenticate(&mut ftp, user, credential)?;
        // Always binary transfer (do not corrupt through text conversion).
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

/// TOFU probe: performs only the TLS handshake of FTPS, captures the fingerprint of the server
/// certificate, and disconnects.
///
/// Can be called before authentication (the TLS upgrade comes before login). The TOFU dialog of the
/// UI asks for acceptance according to the evaluation result (unknown / match / mismatch), and on
/// acceptance records it and then connects normally.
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
    // The probe only aims to obtain the certificate. Close the control connection explicitly
    // (best-effort).
    session.quit();
    captured.ok_or_else(|| {
        AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "FTPS server certificate was not captured during handshake",
        ))
    })
}

/// Logs in with a username / password. When the credential is `None`, it tries an anonymous
/// connection (the password is the email-address-like `anonymous@nextfiler`, and the username is
/// the profile's value, or `anonymous` if empty). Unlike SFTP, private keys and OAuth are not
/// supported.
fn authenticate(
    ftp: &mut RustlsFtpStream,
    profile_user: &str,
    credential: Option<&Credential>,
) -> Result<(), AppError> {
    let (user, password) = match credential {
        Some(Credential::UsernamePassword {
            username, password, ..
        }) => {
            // Prefer the user of the profile (URL), and use the credential's if it is empty.
            let user = if !profile_user.is_empty() {
                profile_user.to_string()
            } else {
                username.clone()
            };
            (user, password.clone())
        }
        None => {
            // Anonymous connection. By convention user=anonymous, and the password is an arbitrary
            // email-address-like string.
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
            return Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-credentials-unusable",
            )));
        }
    };
    ftp.login(&user, &password).map_err(map_ftp_error)
}

/// Maps the suppaftp [`FtpError`] to [`AppError`]. A socket drop is returned as [`AppError::Io`]
/// keeping its disconnect-kind [`ErrorKind`], so the pool's automatic reconnection
/// (`is_disconnect_io_error`) takes effect.
pub(crate) fn map_ftp_error(error: FtpError) -> AppError {
    match error {
        // Errors of the underlying socket pass as is (the ErrorKind is kept).
        FtpError::ConnectionError(io) => AppError::Io(io),
        // TLS errors (including a certificate TOFU rejection) are stated as authentication errors.
        FtpError::SecureError(msg) => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-tls-failed",
            msg.to_string(),
        )),
        FtpError::UnexpectedResponse(resp) => map_response(resp),
        FtpError::BadResponse => AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "FTP response syntax",
            )
            .into_io(ErrorKind::InvalidData),
        ),
        FtpError::InvalidAddress(e) => AppError::InvalidPath(e.to_string().into()),
        FtpError::DataConnectionAlreadyOpen => AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-connection-failed",
                "FTP data connection already open",
            )
            .into_io(ErrorKind::Other),
        ),
    }
}

/// Maps an FTP response code to an [`AppError`] kind.
fn map_response(resp: Response) -> AppError {
    let body = String::from_utf8_lossy(&resp.body).trim().to_string();
    match resp.status {
        // Besides "does not exist", 550 also covers insufficient permission and MKD's "already
        // exists". A single code cannot tell them apart, so they are sorted by inference from the
        // server's reply text (English idioms). Anything indistinguishable stays `Io` rather than
        // falling to "does not exist" (#2139).
        Status::FileUnavailable => classify_550(body),
        // 530: not logged in (authentication failure).
        Status::NotLoggedIn => AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-credentials-rejected",
            body,
        )),
        other => AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("FTP {other:?}: {body}"),
            )
            .into_io(ErrorKind::Other),
        ),
    }
}

/// Infers the [`AppError`] kind from the body of a 550 reply. The reply text depends on the
/// server, but the idioms for insufficient permission, already existing and nonexistent are
/// largely common, so those are picked up. **A 550 that matches none of them stays
/// [`AppError::Io`]** (#2139).
///
/// It used to fall back to [`AppError::PathNotFound`] for the rest, but `PathNotFound` is the only
/// kind that `try_exists` maps to `Ok(false)`, i.e. "definitely does not exist", and it becomes
/// the basis for the permanent deletion of the tag cleanup. If even the permission denials of
/// servers that return non-English reply text fell to "does not exist", the keys of `ftp://` items
/// that really exist would be cleaned up. What cannot be told apart falls to the side of staying
/// "unknown".
///
/// **Best effort**. Because it is a substring check, misclassification derived from file names
/// (e.g. `nonexistent.dat not found` matches `exist`) can happen. To make it strict, pass the
/// operation context (MKD or DELE, etc.) and classify with it.
fn classify_550(body: String) -> AppError {
    let lower = body.to_ascii_lowercase();
    if lower.contains("permission") || lower.contains("denied") || lower.contains("not allowed") {
        AppError::PermissionDenied(body)
    } else if is_not_found_idiom(&lower) {
        AppError::PathNotFound(body)
    } else if lower.contains("exist") {
        // "already exists", "directory exists", etc. (a duplicate for MKD). "does not exist" and
        // the like are picked up first by the nonexistence idioms above.
        AppError::AlreadyExists(body)
    } else {
        AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("FTP 550: {body}"),
            )
            .into_io(ErrorKind::Other),
        )
    }
}

/// Whether the body of a 550 says "does not exist" (English idioms).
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

    /// FTPS hands the Windows chain verifier to the TLS config, so a certificate Windows can
    /// verify is accepted without a prompt (#3223).
    #[test]
    fn test_ftps_passes_the_windows_chain_verifier() {
        let source = crate::source_of!("session.rs");
        let production = source
            .split_once("#[cfg(test)]")
            .expect("the tests module follows the production code")
            .0;
        let code: String = production.split_whitespace().collect();
        assert!(code.contains(
            "build_tofu_tls_config(trusted_certs,host,port,cert_mode,Some(Arc::new(WindowsChainVerifier)),)"
        ));
    }

    /// Moving the wording to the catalog must not change the `io::ErrorKind` that callers
    /// dispatch on (#2975).
    #[test]
    fn connection_io_errors_keep_their_kind() {
        match map_ftp_error(FtpError::BadResponse) {
            AppError::Io(e) => {
                assert_eq!(e.kind(), ErrorKind::InvalidData);
                let expected = ErrorDetail::with_diagnostic(
                    "error-detail-server-response-invalid",
                    "FTP response syntax",
                );
                assert_eq!(e.to_string(), expected.to_string());
            }
            other => panic!("expected Io, got {other:?}"),
        }
        match map_ftp_error(FtpError::DataConnectionAlreadyOpen) {
            AppError::Io(e) => assert_eq!(e.kind(), ErrorKind::Other),
            other => panic!("expected Io, got {other:?}"),
        }
    }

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
        // "does not exist" and "no such file" are PathNotFound, not AlreadyExists.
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

    /// A 550 that matches none of the nonexistence, permission or already-exists idioms does not
    /// fall to `PathNotFound` (#2139). If it did, `try_exists` would map it to `Ok(false)`, i.e.
    /// "definitely does not exist", and on a permission denial from a non-English server the key of
    /// a `ftp://` item that really exists would be counted in the tag cleanup.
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
        let AppError::AuthenticationError(detail) = map_response(resp) else {
            panic!("should be an authentication error");
        };
        // A rejected login tells the user what to do; the server's reply stays as the token.
        let expected = ErrorDetail::key("error-detail-credentials-rejected").to_string();
        let text = detail.to_string();
        assert!(text.starts_with(&expected), "{text}");
        assert!(text.contains("Login incorrect"), "{text}");
    }

    #[test]
    fn test_map_ftp_error_connection_preserves_kind() {
        // Map to Io keeping the disconnect-kind ErrorKind, so the pool's automatic reconnection
        // takes effect.
        let io = std::io::Error::new(ErrorKind::ConnectionReset, "reset");
        let mapped = map_ftp_error(FtpError::ConnectionError(io));
        match mapped {
            AppError::Io(e) => assert_eq!(e.kind(), ErrorKind::ConnectionReset),
            other => panic!("expected Io, got {other:?}"),
        }
    }

    #[test]
    fn test_map_ftp_error_secure_is_auth_error() {
        // A certificate TOFU rejection (SecureError) is presented as an authentication error.
        let mapped = map_ftp_error(FtpError::SecureError("cert rejected".to_string()));
        assert!(matches!(mapped, AppError::AuthenticationError(_)));
    }
}
