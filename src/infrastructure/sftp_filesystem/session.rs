//! Establishing the SSH connection and the SFTP session (#539).
//!
//! Connects to the host with russh, verifies the host key with [`KnownHostsStore`] (TOFU),
//! authenticates with a password / private key / SSH agent (#949), and opens the `sftp` subsystem
//! to obtain a [`russh_sftp::client::SftpSession`]. Everything is async, so the caller
//! ([`super::provider::SftpProvider`]) runs `block_on` on the tokio runtime it owns to bridge to
//! the synchronous
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) contract.

use crate::domain::credential::Credential;
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::sftp_filesystem::agent::{DynAgentClient, connect_agent};
use crate::infrastructure::sftp_filesystem::host_key::{
    CapturedHostKey, HostKeyStatus, KnownHostsStore,
};
use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh_sftp::client::SftpSession as RusshSftpSession;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The acceptance policy for host keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostKeyMode {
    /// Accepts only a key that is recorded and matches (a normal connection).
    Strict,
    /// Accepts any key and only captures the presented key and its evaluation result (the TOFU
    /// probe).
    CaptureOnly,
}

/// The russh client handler. It delegates host key verification to [`KnownHostsStore`].
pub(crate) struct ClientHandler {
    known_hosts: Arc<KnownHostsStore>,
    host: String,
    port: u16,
    mode: HostKeyMode,
    /// The server-presented key captured during verification (the caller refers to it after
    /// connecting).
    captured: Arc<Mutex<Option<CapturedHostKey>>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // A host certificate comes only when the client offers certificate algorithms through
        // `Preferred::host_key_certificates` (the default of russh 0.64 and later is empty, and this code
        // does not set it either). There is no trusted-CA mechanism, so even if one arrives it is
        // not accepted (TOFU is done with the fingerprint of the plain key).
        let server_public_key = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(_) => return Ok(false),
        };
        let fingerprint = server_public_key.fingerprint(HashAlg::Sha256).to_string();
        let status = self
            .known_hosts
            .evaluate(&self.host, self.port, &fingerprint);
        *self.captured.lock().unwrap() = Some(CapturedHostKey {
            fingerprint,
            status: status.clone(),
        });
        let accept = match self.mode {
            HostKeyMode::Strict => status == HostKeyStatus::Match,
            HostKeyMode::CaptureOnly => true,
        };
        Ok(accept)
    }
}

/// An established SFTP session (one SSH connection + the opened SFTP subsystem).
///
/// It is held by the
/// [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) and lent out
/// to unit operations as `&SftpSession`. It satisfies `Send` (because it can be passed across the
/// pool to a background job on another thread).
pub struct SftpSession {
    /// The SSH connection handle. The connection stays alive only while it is held (dropping it
    /// disconnects).
    _ssh: Handle<ClientHandler>,
    /// The SFTP subsystem. Unit operations delegate to it.
    pub(crate) sftp: RusshSftpSession,
}

/// Performs only host key verification, captures the server-presented key, and disconnects (the
/// TOFU probe).
///
/// [`check_server_key`](ClientHandler::check_server_key) is called in the key exchange before
/// authentication, so the fingerprint of the host key and the [`HostKeyStatus`] are obtained
/// without credentials. The UI's TOFU dialog asks whether to accept according to the result of
/// this function (unknown / match / mismatch), and if accepted, records the key with
/// [`KnownHostsStore::insert`] and then connects normally.
pub(crate) async fn probe_host_key(
    config: Arc<client::Config>,
    host: &str,
    port: u16,
    known_hosts: Arc<KnownHostsStore>,
    connect_timeout: Duration,
) -> Result<CapturedHostKey, AppError> {
    let captured: Arc<Mutex<Option<CapturedHostKey>>> = Arc::new(Mutex::new(None));
    let handler = ClientHandler {
        known_hosts,
        host: host.to_string(),
        port,
        // Accepts any key and only captures it (the handshake goes through even if the key is not
        // recorded).
        mode: HostKeyMode::CaptureOnly,
        captured: captured.clone(),
    };
    let connect_fut = client::connect(config, (host, port), handler);
    // When the handshake completes, check_server_key is called and the key goes into captured.
    // The handle is dropped here and the connection is closed (the probe's only purpose is to
    // obtain the key).
    match tokio::time::timeout(connect_timeout, connect_fut).await {
        Ok(Ok(_handle)) => {}
        Ok(Err(e)) => return Err(map_ssh_error(e)),
        Err(_elapsed) => {
            return Err(AppError::Io(
                ErrorDetail::key_with(
                    "error-detail-connect-timeout",
                    vec![("host", format!("{host}:{port}"))],
                )
                .into_io(ErrorKind::TimedOut),
            ));
        }
    }
    captured.lock().unwrap().clone().ok_or_else(|| {
        AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "SFTP host key was not captured during handshake",
        ))
    })
}

/// Connects to the host and goes as far as host key verification ([`HostKeyMode::Strict`]),
/// authentication and establishing the SFTP subsystem (async).
///
/// An unknown or mismatching host key is refused by
/// [`check_server_key`](ClientHandler::check_server_key), and the connection fails with
/// [`AppError::AuthenticationError`] (unknown means TOFU not yet accepted; mismatch means
/// suspected tampering).
pub(crate) async fn establish(
    config: Arc<client::Config>,
    host: &str,
    port: u16,
    user: &str,
    credential: Option<&Credential>,
    known_hosts: Arc<KnownHostsStore>,
    connect_timeout: Duration,
) -> Result<SftpSession, AppError> {
    let mut handle = connect_handle(config, host, port, known_hosts, connect_timeout).await?;

    authenticate(&mut handle, user, credential, connect_timeout).await?;

    // Open the SFTP subsystem.
    let channel = handle.channel_open_session().await.map_err(map_ssh_error)?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(map_ssh_error)?;
    let sftp = RusshSftpSession::new(channel.into_stream())
        .await
        .map_err(map_sftp_error)?;

    Ok(SftpSession { _ssh: handle, sftp })
}

/// Connects to the host and returns a handle that has gone through host key verification
/// ([`HostKeyMode::Strict`]) (authentication is not performed). It is the first half of
/// [`establish`], and the tests for each authentication method use it too.
pub(crate) async fn connect_handle(
    config: Arc<client::Config>,
    host: &str,
    port: u16,
    known_hosts: Arc<KnownHostsStore>,
    connect_timeout: Duration,
) -> Result<Handle<ClientHandler>, AppError> {
    let captured: Arc<Mutex<Option<CapturedHostKey>>> = Arc::new(Mutex::new(None));
    let handler = ClientHandler {
        known_hosts,
        host: host.to_string(),
        port,
        mode: HostKeyMode::Strict,
        captured: captured.clone(),
    };

    // Put a limit on establishing the connection (prevents a hang on an unresponsive server).
    let connect_fut = client::connect(config, (host, port), handler);
    match tokio::time::timeout(connect_timeout, connect_fut).await {
        Ok(Ok(handle)) => Ok(handle),
        // The connection failed. If the host key was refused (unknown / mismatch), make the
        // message easy to understand.
        Ok(Err(e)) => Err(map_connect_error(e, &captured)),
        Err(_elapsed) => Err(AppError::Io(
            ErrorDetail::key_with(
                "error-detail-connect-timeout",
                vec![("host", format!("{host}:{port}"))],
            )
            .into_io(ErrorKind::TimedOut),
        )),
    }
}

/// Authenticates with a password / private key / SSH agent. SFTP requires credentials (anonymous
/// and OAuth are not supported).
///
/// `connect_timeout` also applies to the round trips on the agent route (connecting and the key
/// list). This function is called from the pre-validation of the connect dialog
/// ([`SftpProvider::validate_connection`](super::provider::SftpProvider)) **while it blocks the UI
/// thread synchronously**, so without a limit the UI would simply freeze when it grabs an
/// unresponsive agent.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    credential: Option<&Credential>,
    connect_timeout: Duration,
) -> Result<(), AppError> {
    let success = match credential {
        Some(Credential::UsernamePassword {
            username, password, ..
        }) => {
            let user = resolve_user(user, username)?;
            handle
                .authenticate_password(user, password)
                .await
                .map_err(map_ssh_error)?
                .success()
        }
        Some(Credential::PrivateKey {
            username,
            key_path,
            passphrase,
        }) => {
            let user = resolve_user(user, username)?;
            let key = load_secret_key(key_path, passphrase.as_deref()).map_err(|e| {
                AppError::AuthenticationError(ErrorDetail::key_with(
                    "error-detail-private-key-load-failed",
                    vec![("message", e.to_string())],
                ))
            })?;
            // For an RSA key, choose the best hash the server accepts (rsa-sha2-256/512). For a
            // non-RSA key it is ignored on the PrivateKeyWithHashAlg side.
            let hash_alg: Option<HashAlg> = handle
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten();
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
            handle
                .authenticate_publickey(user, key)
                .await
                .map_err(map_ssh_error)?
                .success()
        }
        Some(Credential::SshAgent { username }) => {
            let user = resolve_user(user, username)?;
            // connect_agent allocates the limit per candidate (if the total budget were applied
            // from outside, then when the first candidate is unresponsive it could not fall back
            // to the working later candidates).
            let mut agent = connect_agent(connect_timeout).await?;
            return authenticate_with_agent(handle, user, &mut agent, connect_timeout).await;
        }
        Some(Credential::AccessKey { .. })
        | Some(Credential::ApiToken { .. })
        | Some(Credential::MegaSession { .. })
        | Some(Credential::Oauth(_))
        | None => {
            return Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-credentials-unusable",
            )));
        }
    };

    if success {
        Ok(())
    } else {
        Err(AppError::AuthenticationError(ErrorDetail::with_diagnostic(
            "error-detail-credentials-rejected",
            "SFTP",
        )))
    }
}

/// Performs public-key authentication with the keys the SSH agent holds (#949).
///
/// An agent can hold several keys, and which one the server accepts is not known in advance, so,
/// as `ssh` does, it **tries them one at a time in the order held**. The signing itself is done
/// on the agent side, so the private key never enters this process.
///
/// If a signing request fails (the agent's confirmation dialog was refused, the key was deleted,
/// and so on), it aborts without moving on to the next key. russh leaves without returning a
/// signature, so the authentication state machine of that connection is left half-way, and the
/// result of trying the next key on the same handle could not be trusted.
///
/// `identity_timeout` applies **only to fetching the key list**. No limit is put on the signing
/// request (for a key registered with `ssh-add -c` the agent shows a confirmation dialog, and
/// waiting for the user's answer is the normal behavior).
pub(crate) async fn authenticate_with_agent(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    agent: &mut DynAgentClient,
    identity_timeout: Duration,
) -> Result<(), AppError> {
    let identities = match tokio::time::timeout(identity_timeout, agent.request_identities()).await
    {
        Ok(result) => result.map_err(|e| {
            AppError::AuthenticationError(ErrorDetail::key_with(
                "error-detail-ssh-agent-list-failed",
                vec![("message", e.to_string())],
            ))
        })?,
        Err(_elapsed) => return Err(agent_timeout_error()),
    };
    if identities.is_empty() {
        return Err(AppError::AuthenticationError(ErrorDetail::key(
            "error-detail-ssh-agent-empty",
        )));
    }

    // For an RSA key, choose the best hash the server accepts (rsa-sha2-256/512). For a non-RSA
    // key russh drops the flags of the signing request to 0, so it can be passed as is.
    let hash_alg: Option<HashAlg> = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten();

    for identity in &identities {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key.clone(), hash_alg, agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate.clone(), hash_alg, agent)
                    .await
            }
        };
        match result {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {
                log::debug!(
                    "SFTP agent auth: server rejected identity '{}'",
                    identity.comment()
                );
            }
            Err(e) => {
                return Err(AppError::AuthenticationError(ErrorDetail::key_with(
                    "error-detail-ssh-agent-sign-failed",
                    vec![
                        ("name", identity.comment().to_string()),
                        ("message", e.to_string()),
                    ],
                )));
            }
        }
    }

    Err(AppError::AuthenticationError(ErrorDetail::key_with(
        "error-detail-ssh-agent-keys-rejected",
        vec![("count", identities.len().to_string())],
    )))
}

/// The error for when the agent did not respond within the deadline. It is aligned with the
/// existing connect timeout, [`AppError::Io`] ([`ErrorKind::TimedOut`]).
fn agent_timeout_error() -> AppError {
    AppError::Io(ErrorDetail::key("error-detail-ssh-agent-timeout").into_io(ErrorKind::TimedOut))
}

/// Decides the user name to connect with. The user of the profile (URL) takes priority, and if it
/// is empty the credential's one is used.
fn resolve_user<'a>(profile_user: &'a str, credential_user: &'a str) -> Result<&'a str, AppError> {
    let user = if !profile_user.is_empty() {
        profile_user
    } else {
        credential_user
    };
    if user.is_empty() {
        Err(AppError::AuthenticationError(ErrorDetail::key(
            "error-detail-username-required",
        )))
    } else {
        Ok(user)
    }
}

/// Maps a connection establishment error to [`AppError`]. A host key refusal gets an
/// easy-to-understand message from the captured evaluation result.
fn map_connect_error(
    error: russh::Error,
    captured: &Arc<Mutex<Option<CapturedHostKey>>>,
) -> AppError {
    // A host key refusal (check_server_key returning false) becomes an error inside russh. If
    // there is a captured evaluation result, state whether the key is unknown (TOFU not yet
    // accepted) or mismatching (suspected tampering).
    if let Some(captured) = captured.lock().unwrap().clone() {
        match captured.status {
            HostKeyStatus::New => {
                return AppError::AuthenticationError(ErrorDetail::key_with(
                    "error-detail-host-key-unknown",
                    vec![("fingerprint", captured.fingerprint.to_string())],
                ));
            }
            HostKeyStatus::Mismatch { stored } => {
                return AppError::AuthenticationError(ErrorDetail::key_with(
                    "error-detail-host-key-mismatch",
                    vec![
                        ("stored", stored.to_string()),
                        ("presented", captured.fingerprint.to_string()),
                    ],
                ));
            }
            HostKeyStatus::Match => {}
        }
    }
    map_ssh_error(error)
}

/// Maps a russh error to [`AppError`]. A socket drop is lowered to a disconnect-kind
/// [`ErrorKind`] of [`AppError::Io`], so that the pool's automatic reconnection
/// (`is_disconnect_io_error`) takes effect.
pub(crate) fn map_ssh_error(error: russh::Error) -> AppError {
    match error {
        // An error of the underlying socket is passed through as is (the ErrorKind is kept).
        russh::Error::IO(e) => AppError::Io(e),
        // Explicit disconnect kinds are treated as a socket drop (the pool reconnects once).
        russh::Error::Disconnect
        | russh::Error::HUP
        | russh::Error::SendError
        | russh::Error::ConnectionTimeout => AppError::Io(std::io::Error::new(
            ErrorKind::ConnectionReset,
            error.to_string(),
        )),
        russh::Error::KeepaliveTimeout | russh::Error::InactivityTimeout => {
            AppError::Io(std::io::Error::new(ErrorKind::TimedOut, error.to_string()))
        }
        russh::Error::Elapsed(_) => {
            AppError::Io(std::io::Error::new(ErrorKind::TimedOut, error.to_string()))
        }
        // Authentication and key related errors go to the authentication error.
        russh::Error::NotAuthenticated
        | russh::Error::NoAuthMethod
        | russh::Error::UnsupportedAuthMethod
        | russh::Error::PacketAuth
        | russh::Error::WrongServerSig
        | russh::Error::Keys(_) => AppError::AuthenticationError(error.to_string().into()),
        other => AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-connection-failed",
            format!("SSH: {other}"),
        )),
    }
}

/// Maps a russh-sftp error to [`AppError`]. SFTP status codes are mapped to the existing
/// [`AppError`] variants, and a channel drop becomes a disconnect-kind [`AppError::Io`].
pub(crate) fn map_sftp_error(error: russh_sftp::client::error::Error) -> AppError {
    use russh_sftp::client::error::Error as SftpError;
    use russh_sftp::protocol::StatusCode;
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => AppError::PathNotFound(status.error_message),
            StatusCode::PermissionDenied => AppError::PermissionDenied(status.error_message),
            _ => AppError::Io(
                ErrorDetail::with_diagnostic(
                    "error-detail-server-operation-failed",
                    format!("SFTP {:?}: {}", status.status_code, status.error_message),
                )
                .into_io(ErrorKind::Other),
            ),
        },
        // A channel / socket drop is treated as a disconnect kind, so that the pool's reconnection
        // takes effect.
        SftpError::IO(msg) | SftpError::UnexpectedBehavior(msg) => {
            AppError::Io(std::io::Error::new(ErrorKind::ConnectionReset, msg))
        }
        SftpError::Timeout => AppError::Io(
            ErrorDetail::key("error-detail-server-timeout").into_io(ErrorKind::TimedOut),
        ),
        other => AppError::Io(
            ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                format!("SFTP: {other}"),
            )
            .into_io(ErrorKind::Other),
        ),
    }
}
