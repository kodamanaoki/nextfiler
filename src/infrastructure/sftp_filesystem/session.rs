//! SSH 接続の確立と SFTP セッション（#539）。
//!
//! russh でホストへ接続し、ホスト鍵を [`KnownHostsStore`] で検証（TOFU）してから
//! パスワード／秘密鍵／SSH エージェント（#949）で認証し、`sftp` サブシステムを開いて
//! [`russh_sftp::client::SftpSession`] を得る。すべて async のため、呼び出し側
//! （[`super::provider::SftpProvider`]）が所有する tokio ランタイム上で `block_on`
//! して同期の [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider)
//! 契約へ橋渡しする。

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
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

/// ホスト鍵の受理ポリシー。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostKeyMode {
    /// 記録済みかつ一致する鍵のみ受理する（通常接続）。
    Strict,
    /// どの鍵も受理し、提示鍵と評価結果を捕捉するだけにする（TOFU プローブ）。
    CaptureOnly,
}

/// russh のクライアントハンドラー。ホスト鍵検証を [`KnownHostsStore`] へ委ねる。
pub(crate) struct ClientHandler {
    known_hosts: Arc<KnownHostsStore>,
    host: String,
    port: u16,
    mode: HostKeyMode,
    /// 検証中に捕捉したサーバー提示鍵（接続後に呼び出し側が参照する）。
    captured: Arc<Mutex<Option<CapturedHostKey>>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // ホスト証明書は、クライアントが `Preferred::host_key_certificates` で証明書アルゴリズムを
        // 提示したときにしか来ない（russh 0.64 の既定は空で、本体も設定しない）。信頼する CA の
        // 仕組みを持たないので、届いても受理しない（TOFU は素の鍵の指紋で行う）。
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

/// 確立済みの SFTP セッション（1 本の SSH 接続 + 開いた SFTP サブシステム）。
///
/// [`ConnectionPool`](crate::infrastructure::connection_filesystem::ConnectionPool) が保持し、
/// 単位操作へ `&SftpSession` として貸し出す。`Send` を満たす（プールを跨いで別スレッドの
/// バックグラウンドジョブへ渡り得るため）。
pub struct SftpSession {
    /// SSH 接続ハンドル。保持している間だけ接続が生きる（drop で切断）。
    _ssh: Handle<ClientHandler>,
    /// SFTP サブシステム。単位操作はここへ委譲する。
    pub(crate) sftp: RusshSftpSession,
}

/// ホスト鍵検証だけを行い、サーバー提示鍵を捕捉して切断する（TOFU プローブ）。
///
/// 認証前の鍵交換で [`check_server_key`](ClientHandler::check_server_key) が呼ばれるため、
/// 資格情報なしでホスト鍵のフィンガープリントと [`HostKeyStatus`] を得られる。UI の TOFU
/// ダイアログが、本関数の結果（未知／一致／不一致）に応じて受理を確認し、受理なら
/// [`KnownHostsStore::insert`] で記録してから通常接続する。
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
        // どの鍵も受理して捕捉するだけ（記録済みでなくてもハンドシェイクを通す）。
        mode: HostKeyMode::CaptureOnly,
        captured: captured.clone(),
    };
    let connect_fut = client::connect(config, (host, port), handler);
    // ハンドシェイク完了で check_server_key が呼ばれ、captured に鍵が入る。ハンドルは
    // ここで drop し接続を閉じる（プローブは鍵取得だけが目的）。
    match tokio::time::timeout(connect_timeout, connect_fut).await {
        Ok(Ok(_handle)) => {}
        Ok(Err(e)) => return Err(map_ssh_error(e)),
        Err(_elapsed) => {
            return Err(AppError::Io(std::io::Error::new(
                ErrorKind::TimedOut,
                format!("SFTP connect timed out: {host}:{port}"),
            )));
        }
    }
    captured.lock().unwrap().clone().ok_or_else(|| {
        AppError::InternalError(
            "SFTP host key was not captured during handshake"
                .to_string()
                .into(),
        )
    })
}

/// ホストへ接続し、ホスト鍵検証（[`HostKeyMode::Strict`]）・認証・SFTP サブシステム確立まで
/// 行う（async）。
///
/// 未知／不一致のホスト鍵は [`check_server_key`](ClientHandler::check_server_key) が拒否し、
/// 接続は [`AppError::AuthenticationError`] で失敗する（未知は TOFU 未受理、不一致は改竄疑い）。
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

    // SFTP サブシステムを開く。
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

/// ホストへ接続し、ホスト鍵検証（[`HostKeyMode::Strict`]）まで済ませたハンドルを返す
/// （認証は行わない）。[`establish`] の前半で、認証方式ごとのテストからも使う。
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

    // 接続確立に上限を設ける（無応答サーバーでのハングを防ぐ）。
    let connect_fut = client::connect(config, (host, port), handler);
    match tokio::time::timeout(connect_timeout, connect_fut).await {
        Ok(Ok(handle)) => Ok(handle),
        // 接続失敗。ホスト鍵拒否（未知／不一致）なら分かりやすいメッセージにする。
        Ok(Err(e)) => Err(map_connect_error(e, &captured)),
        Err(_elapsed) => Err(AppError::Io(std::io::Error::new(
            ErrorKind::TimedOut,
            format!("SFTP connect timed out: {host}:{port}"),
        ))),
    }
}

/// パスワード／秘密鍵／SSH エージェントで認証する。SFTP は資格情報必須（匿名・OAuth は非対応）。
///
/// `connect_timeout` はエージェント経路の往復（接続・鍵一覧）にも適用する。この関数は接続
/// ダイアログの事前検証（[`SftpProvider::validate_connection`](super::provider::SftpProvider)）
/// から **UI スレッドを同期でブロックしたまま**呼ばれるため、応答しないエージェントを掴んだ
/// ときに上限が無いと UI がそのまま止まる。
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
                AppError::AuthenticationError(format!("failed to load private key: {e}").into())
            })?;
            // RSA 鍵はサーバーが受け入れる最良のハッシュ（rsa-sha2-256/512）を選ぶ。
            // 非 RSA 鍵では PrivateKeyWithHashAlg 側で無視される。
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
            // 上限は connect_agent が候補ごとに割り振る（総枠を外から被せると、先頭候補が
            // 無応答のときに動作中の後続候補へフォールバックできない）。
            let mut agent = connect_agent(connect_timeout).await?;
            return authenticate_with_agent(handle, user, &mut agent, connect_timeout).await;
        }
        Some(Credential::AccessKey { .. })
        | Some(Credential::ApiToken { .. })
        | Some(Credential::MegaSession { .. })
        | Some(Credential::Oauth(_))
        | None => {
            return Err(AppError::AuthenticationError(
                "SFTP requires a password, private key, or SSH agent credential"
                    .to_string()
                    .into(),
            ));
        }
    };

    if success {
        Ok(())
    } else {
        Err(AppError::AuthenticationError(
            "SFTP authentication failed (credentials rejected)"
                .to_string()
                .into(),
        ))
    }
}

/// SSH エージェントが保持する鍵で公開鍵認証を行う（#949）。
///
/// エージェントは複数の鍵を持ちうるが、サーバーがどれを受け入れるかは事前に分からないため、
/// `ssh` と同じく**保持順に 1 つずつ試す**。署名そのものはエージェント側で行われるため、
/// 秘密鍵はこのプロセスに入らない。
///
/// 署名要求が失敗した場合（エージェントの確認ダイアログ拒否・鍵の削除など）は次の鍵へ進まず
/// 中断する。russh は署名を返さずに抜けるため、その接続の認証ステートマシンは途中のままになり、
/// 同じハンドルで次の鍵を試しても結果が信用できないため。
///
/// `identity_timeout` は**鍵一覧の取得だけ**に適用する。署名要求には上限を設けない
/// （`ssh-add -c` で登録した鍵はエージェントが確認ダイアログを出し、利用者の応答を待つのが
/// 正常な振る舞いのため）。
pub(crate) async fn authenticate_with_agent(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    agent: &mut DynAgentClient,
    identity_timeout: Duration,
) -> Result<(), AppError> {
    let identities = match tokio::time::timeout(identity_timeout, agent.request_identities()).await
    {
        Ok(result) => result.map_err(|e| {
            AppError::AuthenticationError(
                format!("failed to list SSH agent identities: {e}").into(),
            )
        })?,
        Err(_elapsed) => return Err(agent_timeout_error("listing identities")),
    };
    if identities.is_empty() {
        return Err(AppError::AuthenticationError(
            "the SSH agent holds no identity (add one with `ssh-add`)"
                .to_string()
                .into(),
        ));
    }

    // RSA 鍵はサーバーが受け入れる最良のハッシュ（rsa-sha2-256/512）を選ぶ。非 RSA 鍵では
    // russh が署名要求のフラグを 0 に落とすため、そのまま渡してよい。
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
                return Err(AppError::AuthenticationError(
                    format!(
                        "SSH agent failed to sign with identity '{}': {e}",
                        identity.comment()
                    )
                    .into(),
                ));
            }
        }
    }

    Err(AppError::AuthenticationError(
        format!(
            "SFTP authentication failed (the server rejected all {} SSH agent identities)",
            identities.len()
        )
        .into(),
    ))
}

/// エージェントが期限内に応答しなかったときのエラー。既存の接続タイムアウトと同じ
/// [`AppError::Io`]（[`ErrorKind::TimedOut`]）に揃える。
fn agent_timeout_error(what: &str) -> AppError {
    AppError::Io(std::io::Error::new(
        ErrorKind::TimedOut,
        format!("SSH agent did not respond while {what}"),
    ))
}

/// 接続に使うユーザー名を決める。プロファイル（URL）のユーザーを優先し、空なら資格情報側を使う。
fn resolve_user<'a>(profile_user: &'a str, credential_user: &'a str) -> Result<&'a str, AppError> {
    let user = if !profile_user.is_empty() {
        profile_user
    } else {
        credential_user
    };
    if user.is_empty() {
        Err(AppError::AuthenticationError(
            "SFTP username is required".to_string().into(),
        ))
    } else {
        Ok(user)
    }
}

/// 接続確立エラーを [`AppError`] へ写像する。ホスト鍵拒否は捕捉した評価結果で
/// 分かりやすいメッセージにする。
fn map_connect_error(
    error: russh::Error,
    captured: &Arc<Mutex<Option<CapturedHostKey>>>,
) -> AppError {
    // ホスト鍵拒否（check_server_key が false）は russh 内部でエラーになる。捕捉した
    // 評価結果があれば、未知（TOFU 未受理）か不一致（改竄疑い）かを明示する。
    if let Some(captured) = captured.lock().unwrap().clone() {
        match captured.status {
            HostKeyStatus::New => {
                return AppError::AuthenticationError(
                    format!(
                        "unknown host key (not yet trusted): {}",
                        captured.fingerprint
                    )
                    .into(),
                );
            }
            HostKeyStatus::Mismatch { stored } => {
                return AppError::AuthenticationError(format!(
                    "host key mismatch! stored={stored} presented={} — possible man-in-the-middle",
                    captured.fingerprint
                ).into());
            }
            HostKeyStatus::Match => {}
        }
    }
    map_ssh_error(error)
}

/// russh のエラーを [`AppError`] へ写像する。ソケット断は [`AppError::Io`] の切断系
/// [`ErrorKind`] へ落とし、プールの自動再接続（`is_disconnect_io_error`）を効かせる。
pub(crate) fn map_ssh_error(error: russh::Error) -> AppError {
    match error {
        // 下層ソケットのエラーはそのまま（ErrorKind を保持）。
        russh::Error::IO(e) => AppError::Io(e),
        // 明示的な切断系はソケット断として扱う（プールが 1 回再接続する）。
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
        // 認証・鍵まわりは認証エラーへ。
        russh::Error::NotAuthenticated
        | russh::Error::NoAuthMethod
        | russh::Error::UnsupportedAuthMethod
        | russh::Error::PacketAuth
        | russh::Error::WrongServerSig
        | russh::Error::Keys(_) => AppError::AuthenticationError(error.to_string().into()),
        other => AppError::InternalError(format!("SSH error: {other}").into()),
    }
}

/// russh-sftp のエラーを [`AppError`] へ写像する。SFTP ステータスコードを既存の
/// [`AppError`] 種別へ対応させ、チャネル断は切断系 [`AppError::Io`] にする。
pub(crate) fn map_sftp_error(error: russh_sftp::client::error::Error) -> AppError {
    use russh_sftp::client::error::Error as SftpError;
    use russh_sftp::protocol::StatusCode;
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => AppError::PathNotFound(status.error_message),
            StatusCode::PermissionDenied => AppError::PermissionDenied(status.error_message),
            _ => AppError::Io(std::io::Error::other(format!(
                "SFTP error ({:?}): {}",
                status.status_code, status.error_message
            ))),
        },
        // チャネル／ソケット断は切断系として扱い、プールの再接続を効かせる。
        SftpError::IO(msg) | SftpError::UnexpectedBehavior(msg) => {
            AppError::Io(std::io::Error::new(ErrorKind::ConnectionReset, msg))
        }
        SftpError::Timeout => {
            AppError::Io(std::io::Error::new(ErrorKind::TimedOut, "SFTP timeout"))
        }
        other => AppError::Io(std::io::Error::other(format!("SFTP error: {other}"))),
    }
}
