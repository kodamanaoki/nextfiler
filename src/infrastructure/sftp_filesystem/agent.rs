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
//!
//! 上限は**候補ごと**に与える（総枠を候補数で等分する）。総枠だけを外側で被せると、先頭候補が
//! 無応答のまま枠を食い潰したときに、動作中の後続候補（既定パイプ・Pageant）が一度も試されない。

use crate::domain::error::AppError;
use russh::keys::agent::client::{AgentClient, AgentStream};
use std::future::Future;
use std::time::Duration;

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

/// 候補を順に試し、最初に応答したエージェントを返す。
///
/// `total_timeout` は**候補数で等分**して 1 候補ずつに与える。総枠を全体へ被せるだけだと、
/// 先頭候補が無応答（名前付きパイプが busy を返し続ける／接続後に沈黙する）のときにそこで
/// 枠を使い切り、動作中の後続候補が一度も試されない。等分すれば「期限到達も 1 候補の失敗」
/// としてループへ戻り、残りを試したうえで総待ち時間は `total_timeout` 以下に収まる。
///
/// `connect` を引数に取るのは、実際のエージェントを立てずにフォールバック挙動を単体テスト
/// できるようにするため。
async fn connect_first_responding<F, Fut>(
    endpoints: &[AgentEndpoint],
    total_timeout: Duration,
    mut connect: F,
) -> Result<DynAgentClient, AppError>
where
    F: FnMut(AgentEndpoint) -> Fut,
    Fut: Future<Output = Result<DynAgentClient, String>>,
{
    let per_endpoint = total_timeout / endpoints.len().max(1) as u32;
    let mut failures = Vec::new();
    for endpoint in endpoints {
        match tokio::time::timeout(per_endpoint, connect(endpoint.clone())).await {
            Ok(Ok(client)) => {
                log::debug!("SSH agent connected via {}", endpoint.describe());
                return Ok(client);
            }
            Ok(Err(reason)) => failures.push(format!("{}: {reason}", endpoint.describe())),
            Err(_elapsed) => failures.push(format!(
                "{}: did not respond within {:?}",
                endpoint.describe(),
                per_endpoint
            )),
        }
    }
    Err(AppError::AuthenticationError(
        format!("no SSH agent available (tried {})", failures.join("; ")).into(),
    ))
}

/// 動作中の SSH エージェントへ接続する。優先順は [`endpoints`] のとおり。
///
/// どの経路にも繋がらなければ、試した経路とその理由（失敗か期限到達か）を並べた
/// [`AppError::AuthenticationError`] を返す。総待ち時間は `total_timeout` 以下。
pub(crate) async fn connect_agent(total_timeout: Duration) -> Result<DynAgentClient, AppError> {
    let ssh_auth_sock = std::env::var("SSH_AUTH_SOCK").ok();
    let endpoints = endpoints(ssh_auth_sock.as_deref());
    connect_first_responding(&endpoints, total_timeout, |endpoint| async move {
        connect_endpoint(&endpoint).await
    })
    .await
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

    /// テスト用の当たり障りのないクライアント（相手側は繋がない。返り値の同一性は見ない）。
    fn dummy_client() -> DynAgentClient {
        let (client_io, server_io) = tokio::io::duplex(64);
        // 相手側を drop すると以後の I/O が EOF になるが、この値は「どの候補が勝ったか」を
        // 判定するためだけに使い、通信はしない。
        drop(server_io);
        AgentClient::connect(client_io).dynamic()
    }

    fn block_on<T>(fut: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    /// 先頭候補が沈黙しても、期限到達を 1 候補の失敗として扱い後続候補へフォールバックする。
    ///
    /// 総枠を全体へ被せる実装では、ここで先頭候補が枠を使い切り 2 番目が試されない。
    #[test]
    fn test_falls_back_when_the_first_endpoint_never_responds() {
        let list = vec![
            AgentEndpoint::NamedPipe(r"\\.\pipe\silent".to_string()),
            AgentEndpoint::Pageant,
        ];
        let attempted = std::cell::RefCell::new(Vec::new());
        let result = block_on(connect_first_responding(
            &list,
            Duration::from_millis(400),
            |endpoint| {
                attempted.borrow_mut().push(endpoint.describe());
                async move {
                    match endpoint {
                        // 応答しない候補。期限で打ち切られるはず。
                        AgentEndpoint::NamedPipe(_) => std::future::pending().await,
                        // 実接続と同じく往復ぶんの時間がかかる候補にする。即座に Ready な
                        // future は残り 0 の枠でも通ってしまい、予算配分の誤りを検出できない。
                        AgentEndpoint::Pageant => {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            Ok(dummy_client())
                        }
                    }
                }
            },
        ));
        assert!(result.is_ok(), "the second endpoint must be reached");
        assert_eq!(
            attempted.into_inner(),
            vec![r"\\.\pipe\silent".to_string(), "Pageant".to_string()]
        );
    }

    /// 全候補が期限に達したら、どれが応答しなかったかを列挙したエラーになる。
    #[test]
    fn test_reports_every_endpoint_when_all_time_out() {
        let list = vec![
            AgentEndpoint::NamedPipe(r"\\.\pipe\silent".to_string()),
            AgentEndpoint::Pageant,
        ];
        // `DynAgentClient` は Debug を実装しないため `expect_err` は使えない。
        let result = block_on(connect_first_responding(
            &list,
            Duration::from_millis(200),
            |_endpoint| async move { std::future::pending().await },
        ));
        let Err(err) = result else {
            panic!("no endpoint responded, so this must be an error");
        };
        match err {
            AppError::AuthenticationError(message) => {
                assert!(
                    message.to_string().contains(r"\\.\pipe\silent"),
                    "{message}"
                );
                assert!(message.to_string().contains("Pageant"), "{message}");
                assert_eq!(
                    message.to_string().matches("did not respond").count(),
                    2,
                    "both endpoints must be reported as timed out: {message}"
                );
            }
            other => panic!("expected AuthenticationError, got {other:?}"),
        }
    }

    /// 候補ごとの上限を合計しても総枠を超えない（UI スレッドの待ち時間上限を保つ）。
    #[test]
    fn test_total_wait_stays_within_the_budget() {
        let list = vec![
            AgentEndpoint::NamedPipe(r"\\.\pipe\a".to_string()),
            AgentEndpoint::NamedPipe(r"\\.\pipe\b".to_string()),
            AgentEndpoint::Pageant,
        ];
        let budget = Duration::from_millis(300);
        let elapsed = block_on(async {
            let started = tokio::time::Instant::now();
            let _ = connect_first_responding(&list, budget, |_endpoint| async move {
                std::future::pending().await
            })
            .await;
            started.elapsed()
        });
        assert!(
            elapsed < budget * 2,
            "the whole sweep must stay near the budget, took {elapsed:?}"
        );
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
            let mut client = connect_agent(Duration::from_secs(20))
                .await
                .expect("no SSH agent available");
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
