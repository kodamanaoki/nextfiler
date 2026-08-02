//! SSH エージェント接続（#949）。
//!
//! Windows で動作しているエージェント（OpenSSH agent の名前付きパイプ／PuTTY Pageant）へ
//! 繋ぎ、[`russh`] の [`AgentClient`] を返す。[`AgentClient`] は
//! [`Signer`](russh::auth::Signer) を実装しているため、
//! [`session::authenticate`](super::session) がそのまま
//! `authenticate_publickey_with` へ渡して署名を委譲できる。
//!
//! # 接続先の選択順
//!
//! 1. 環境変数 `SSH_AUTH_SOCK`（設定されていれば名前付きパイプ名として扱う）。
//!    1Password / gpg4win / WSL ブリッジ等はここでパイプ名を公開する。
//! 2. OpenSSH for Windows の既定パイプ [`OPENSSH_AGENT_PIPE`]。
//! 3. Pageant（PuTTY 系）。
//!
//! 「エージェントが動いていない」は最も起こりやすい失敗のため、全経路が失敗したときは
//! **試した経路と各エラーを列挙**したメッセージを返す（どれを起動すべきか判断できるように）。

use crate::domain::error::AppError;
use russh::keys::agent::client::{AgentClient, AgentStream};

/// OpenSSH for Windows のエージェントが待ち受ける既定の名前付きパイプ。
pub(crate) const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// 接続先の異なる [`AgentClient`] を単一の型で扱うための別名
/// （名前付きパイプと Pageant はストリーム型が異なる）。
pub(crate) type DynAgentClient = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// エージェントへの接続経路。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentEndpoint {
    /// 名前付きパイプ（OpenSSH agent 互換）。
    NamedPipe(String),
    /// Pageant（PuTTY）。
    Pageant,
}

impl AgentEndpoint {
    /// ログ・エラーメッセージ用の表示名。
    fn describe(&self) -> String {
        match self {
            AgentEndpoint::NamedPipe(path) => path.clone(),
            AgentEndpoint::Pageant => "Pageant".to_string(),
        }
    }
}

/// 試行する接続経路を優先順に並べる。
///
/// `ssh_auth_sock` は環境変数 `SSH_AUTH_SOCK` の値（未設定なら `None`）。既定パイプと同じ値が
/// 入っていることもあるため**重複は畳む**（同じ経路のエラーを 2 度並べない）。
fn endpoints(ssh_auth_sock: Option<&str>) -> Vec<AgentEndpoint> {
    let mut list = Vec::new();
    if let Some(sock) = ssh_auth_sock {
        let sock = sock.trim();
        if !sock.is_empty() {
            list.push(AgentEndpoint::NamedPipe(sock.to_string()));
        }
    }
    let default_pipe = AgentEndpoint::NamedPipe(OPENSSH_AGENT_PIPE.to_string());
    if !list.contains(&default_pipe) {
        list.push(default_pipe);
    }
    list.push(AgentEndpoint::Pageant);
    list
}

/// 単一の経路へ接続し、**疎通まで確かめて**から返す。
///
/// ストリームが張れただけでは「エージェントが動いている」とは限らない。実際、Pageant が
/// 起動していない環境でも [`AgentClient::connect_pageant`] は成功し、最初の要求で
/// `early eof` になる。ここで鍵一覧を 1 往復させて確かめておかないと、動いていない経路を
/// 掴んだまま次の候補へ進めず、利用者には理由の分からない I/O エラーだけが出る。
async fn connect_endpoint(endpoint: &AgentEndpoint) -> Result<DynAgentClient, String> {
    let mut client = match endpoint {
        AgentEndpoint::NamedPipe(path) => AgentClient::connect_named_pipe(path)
            .await
            .map_err(|e| e.to_string())?
            .dynamic(),
        AgentEndpoint::Pageant => AgentClient::connect_pageant()
            .await
            .map_err(|e| e.to_string())?
            .dynamic(),
    };
    client
        .request_identities()
        .await
        .map_err(|e| format!("connected but not responding ({e})"))?;
    Ok(client)
}

/// 動作中の SSH エージェントへ接続する。優先順は [`endpoints`] のとおり。
///
/// どの経路にも繋がらなければ、試した経路とその理由を並べた
/// [`AppError::AuthenticationError`] を返す。
pub(crate) async fn connect_agent() -> Result<DynAgentClient, AppError> {
    let ssh_auth_sock = std::env::var("SSH_AUTH_SOCK").ok();
    let mut failures = Vec::new();
    for endpoint in endpoints(ssh_auth_sock.as_deref()) {
        match connect_endpoint(&endpoint).await {
            Ok(client) => {
                log::debug!("SSH agent connected via {}", endpoint.describe());
                return Ok(client);
            }
            Err(reason) => failures.push(format!("{}: {reason}", endpoint.describe())),
        }
    }
    Err(AppError::AuthenticationError(format!(
        "no SSH agent available (tried {})",
        failures.join("; ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_endpoints_without_env_uses_default_pipe_then_pageant() {
        let list = endpoints(None);
        assert_eq!(
            list,
            vec![
                AgentEndpoint::NamedPipe(OPENSSH_AGENT_PIPE.to_string()),
                AgentEndpoint::Pageant,
            ]
        );
    }

    #[test]
    fn test_endpoints_prefers_ssh_auth_sock() {
        let list = endpoints(Some(r"\\.\pipe\custom-agent"));
        assert_eq!(
            list,
            vec![
                AgentEndpoint::NamedPipe(r"\\.\pipe\custom-agent".to_string()),
                AgentEndpoint::NamedPipe(OPENSSH_AGENT_PIPE.to_string()),
                AgentEndpoint::Pageant,
            ]
        );
    }

    #[test]
    fn test_endpoints_dedupes_env_equal_to_default() {
        // SSH_AUTH_SOCK が既定パイプと同一なら 1 度しか試さない（同じ失敗を 2 行並べない）。
        let list = endpoints(Some(OPENSSH_AGENT_PIPE));
        assert_eq!(
            list,
            vec![
                AgentEndpoint::NamedPipe(OPENSSH_AGENT_PIPE.to_string()),
                AgentEndpoint::Pageant,
            ]
        );
    }

    #[test]
    fn test_endpoints_ignores_blank_env() {
        // 空・空白のみの SSH_AUTH_SOCK は「未設定」と同じに扱う（空パイプ名で試さない）。
        assert_eq!(endpoints(Some("")), endpoints(None));
        assert_eq!(endpoints(Some("   ")), endpoints(None));
    }

    /// 実際に動作中のエージェントへ繋いで鍵一覧を取得する（CI 非対象）。実行:
    /// `cargo test --lib sftp_filesystem::agent::tests::live_agent -- --ignored --nocapture`
    #[test]
    #[ignore = "requires a running SSH agent (OpenSSH agent or Pageant)"]
    fn live_agent_lists_identities() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut client = connect_agent().await.expect("no SSH agent available");
            let identities = client.request_identities().await.unwrap();
            println!("agent identities: {}", identities.len());
            for id in &identities {
                println!("  {:?} {}", id.public_key().algorithm(), id.comment());
            }
            assert!(
                !identities.is_empty(),
                "the agent holds no identity; add one with `ssh-add`"
            );
        });
    }
}
