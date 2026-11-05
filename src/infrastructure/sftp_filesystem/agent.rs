//! SSH agent connection (#949).
//!
//! Connects to an agent running on Windows (the named pipe of the OpenSSH agent / PuTTY Pageant)
//! and returns the [`AgentClient`] of [`russh`]. [`AgentClient`] implements
//! [`Signer`](russh::auth::Signer), so [`session::authenticate`](super::session) can pass it as is
//! to `authenticate_publickey_with` and delegate the signing.
//!
//! # Order in which destinations are chosen
//!
//! 1. The environment variable `SSH_AUTH_SOCK` (if set, it is treated as a named pipe name).
//!    1Password / gpg4win / WSL bridges and the like publish their pipe name here.
//! 2. The default pipe of OpenSSH for Windows, [`OPENSSH_AGENT_PIPE`].
//! 3. Pageant (the PuTTY family).
//!
//! "The agent is not running" is the most likely failure, so when every route fails, the message
//! returned **lists the routes tried and each error** (so that one can tell which to start).
//!
//! The limit is given **per candidate** (the total budget is divided equally by the number of
//! candidates). If only a total budget were applied from outside, then when the first candidate
//! stays unresponsive and eats up the budget, the working later candidates (the default pipe and
//! Pageant) would never be tried.

use crate::domain::error::{AppError, ErrorDetail};
use russh::keys::agent::client::{AgentClient, AgentStream};
use std::future::Future;
use std::time::Duration;

/// The default named pipe on which the OpenSSH for Windows agent listens.
pub(crate) const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// An alias for handling [`AgentClient`]s with different destinations as a single type (the
/// named pipe and Pageant have different stream types).
pub(crate) type DynAgentClient = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// A route for connecting to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentEndpoint {
    /// A named pipe (OpenSSH agent compatible).
    NamedPipe(String),
    /// Pageant (PuTTY).
    Pageant,
}

impl AgentEndpoint {
    /// The display name for logs and error messages.
    fn describe(&self) -> String {
        match self {
            AgentEndpoint::NamedPipe(path) => path.clone(),
            AgentEndpoint::Pageant => "Pageant".to_string(),
        }
    }
}

/// Lists the connection routes to try, in priority order.
///
/// `ssh_auth_sock` is the value of the environment variable `SSH_AUTH_SOCK` (`None` if unset).
/// It may hold the same value as the default pipe, so **duplicates are deduplicated** (the error
/// of the same route is not listed twice).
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

/// Connects to a single route and returns only **after confirming that it works**.
///
/// A stream being established does not mean that "the agent is running". In fact, even in an
/// environment where Pageant is not running, [`AgentClient::connect_pageant`] succeeds and the
/// first request ends in `early eof`. Unless the key list is fetched here in one round trip to
/// confirm it, the code keeps holding a route that is not working, cannot move on to the next
/// candidate, and the user sees only an I/O error whose reason is unclear.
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

/// Tries the candidates in order and returns the first agent that responds.
///
/// `total_timeout` is **divided equally by the number of candidates** and given to one candidate
/// at a time. If the total budget were merely applied to the whole, then when the first candidate
/// is unresponsive (the named pipe keeps returning busy / it falls silent after connecting) the
/// budget would be used up there and the working later candidates would never be tried. With an
/// equal division, "reaching the deadline" is also treated as the failure of one candidate and
/// control returns to the loop, and after the rest are tried the total wait stays within
/// `total_timeout`.
///
/// `connect` is taken as an argument so that the fallback behavior can be unit-tested without
/// standing up a real agent.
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
    Err(AppError::AuthenticationError(ErrorDetail::with_diagnostic(
        "error-detail-ssh-agent-unavailable",
        failures.join("; "),
    )))
}

/// Connects to a running SSH agent. The priority order is that of [`endpoints`].
///
/// If no route connects, it returns an [`AppError::AuthenticationError`] listing the routes tried
/// and the reason for each (a failure or reaching the deadline). The total wait is at most
/// `total_timeout`.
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
        // If SSH_AUTH_SOCK equals the default pipe, it is tried only once (the same failure is not
        // listed on two lines).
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
        // An SSH_AUTH_SOCK that is empty or only whitespace is treated the same as "unset" (it is
        // not tried with an empty pipe name).
        assert_eq!(endpoints(Some("")), endpoints(None));
        assert_eq!(endpoints(Some("   ")), endpoints(None));
    }

    /// A harmless client for tests (the other side is not connected; the identity of the return
    /// value is not examined).
    fn dummy_client() -> DynAgentClient {
        let (client_io, server_io) = tokio::io::duplex(64);
        // Dropping the other side makes later I/O hit EOF, but this value is used only to decide
        // "which candidate won" and does no communication.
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

    /// Even if the first candidate falls silent, reaching the deadline is treated as the failure of
    /// one candidate and the code falls back to the later candidates.
    ///
    /// With an implementation that applies the total budget to the whole, the first candidate here
    /// uses up the budget and the second is not tried.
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
                        // A candidate that does not respond. It should be cut off at the deadline.
                        AgentEndpoint::NamedPipe(_) => std::future::pending().await,
                        // Make it a candidate that takes the time of a round trip, as a real
                        // connection does. A future that is immediately Ready would pass even
                        // with a budget of 0 left, and could not detect a wrong budget split.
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

    /// If every candidate reaches the deadline, the result is an error that lists which ones did
    /// not respond.
    #[test]
    fn test_reports_every_endpoint_when_all_time_out() {
        let list = vec![
            AgentEndpoint::NamedPipe(r"\\.\pipe\silent".to_string()),
            AgentEndpoint::Pageant,
        ];
        // `DynAgentClient` does not implement Debug, so `expect_err` cannot be used.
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

    /// The per-candidate limits do not exceed the total budget even when summed (this keeps the
    /// wait-time cap of the UI thread).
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

    /// Connects to a really running agent and fetches the key list (not part of CI). Run with:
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
