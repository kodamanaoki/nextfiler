//! The [`ReleaseSource`] implementation that fetches the latest release from GitHub Releases
//! (#803).
//!
//! There is only one communication target, `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest`.
//! No authentication is needed (the anonymous API of a public repository), and only User-Agent and
//! Accept are sent. `/releases/latest` returns the latest stable version, excluding drafts and
//! prereleases.
//!
//! [`ReleaseSource::latest_release`] is a synchronous method, so async reqwest is bridged with
//! [`block_on_async`], the same as the existing cloud FSs. **Do not call it from the UI thread**
//! (the caller runs it on a background thread and passes the result to the UI with `AppMessage`).

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::update_check::{ReleaseInfo, ReleaseSource};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::http_client;
use serde::Deserialize;
use std::time::Duration;

/// The default API base URL. Only tests replace it, with [`GitHubReleaseSource::with_api_base`].
const DEFAULT_API_BASE: &str = "https://api.github.com";
/// The repository whose updates are checked (`owner/repo`).
///
/// It must be the same repository as the URL that the About dialog (#1183) points to, so it is made
/// public so that the tests over there can reference it.
pub(crate) const REPO: &str = "kodamanaoki/nextfiler";
/// The upper limit on waiting for a response. It runs on a background thread right after startup,
/// so the UI does not stop, but it is not made to wait forever.
const TIMEOUT_SECS: u64 = 10;

/// Picks up only the fields used from the response of `/releases/latest`.
#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
    html_url: String,
}

pub struct GitHubReleaseSource {
    client: reqwest::Client,
    api_base: String,
}

impl GitHubReleaseSource {
    pub fn new() -> Self {
        Self::with_api_base(DEFAULT_API_BASE)
    }

    /// Creates with the API base URL replaced (to point at a mock server in tests).
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        // The GitHub API requires a User-Agent (403 without it). The version is included.
        let client = http_client::builder()
            .timeout(Duration::from_secs(TIMEOUT_SECS))
            .user_agent(concat!("nextfiler/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|e| {
                // Even if the builder fails, there is no need to give up starting up just for the
                // update check.
                log::warn!("failed to build update-check HTTP client ({e}); using default");
                http_client::new_client()
            });
        Self {
            client,
            api_base: api_base.into(),
        }
    }

    fn latest_release_url(&self) -> String {
        format!(
            "{}/repos/{REPO}/releases/latest",
            self.api_base.trim_end_matches('/')
        )
    }
}

impl Default for GitHubReleaseSource {
    fn default() -> Self {
        Self::new()
    }
}

impl ReleaseSource for GitHubReleaseSource {
    /// Every failure is rounded to [`AppError::Unknown`]. The caller (`update_check_service`) does
    /// not branch on the content and only writes it to the log, so there is no point in
    /// distinguishing kinds.
    fn latest_release(&self) -> Result<ReleaseInfo, AppError> {
        let url = self.latest_release_url();
        let client = self.client.clone();

        let release = block_on_async(async move {
            let response = client
                .get(&url)
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .map_err(|e| {
                    AppError::Unknown(ErrorDetail::with_diagnostic(
                        "error-detail-update-check-failed",
                        format!("request: {e}"),
                    ))
                })?;

            let status = response.status();
            if !status.is_success() {
                // No release yet (404) and rate limiting (403) also come here.
                return Err(AppError::Unknown(ErrorDetail::with_diagnostic(
                    "error-detail-update-check-failed",
                    format!("HTTP {status}"),
                )));
            }

            response.json::<LatestRelease>().await.map_err(|e| {
                AppError::Unknown(ErrorDetail::with_diagnostic(
                    "error-detail-update-check-failed",
                    format!("response: {e}"),
                ))
            })
        })??;

        Ok(ReleaseInfo {
            tag: release.tag_name,
            html_url: release.html_url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;

    const LATEST_PATH: &str = "/repos/kodamanaoki/nextfiler/releases/latest";

    #[test]
    fn returns_tag_and_page_url() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .with_status(200)
            .with_body(
                r#"{"tag_name":"v1.2.3",
                    "html_url":"https://github.com/kodamanaoki/nextfiler/releases/tag/v1.2.3",
                    "name":"1.2.3","draft":false,"prerelease":false}"#,
            )
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        let info = source.latest_release().expect("should parse the release");

        assert_eq!(info.tag, "v1.2.3");
        assert_eq!(
            info.html_url,
            "https://github.com/kodamanaoki/nextfiler/releases/tag/v1.2.3"
        );
    }

    /// The GitHub API requires a User-Agent. Without it the result is 403, so what is sent is
    /// pinned.
    #[test]
    fn sends_user_agent_and_accept_headers() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .match_header(
                "user-agent",
                concat!("nextfiler/", env!("CARGO_PKG_VERSION")),
            )
            .match_header("accept", "application/vnd.github+json")
            .with_status(200)
            .with_body(r#"{"tag_name":"v1.0.0","html_url":"https://example.test/r"}"#)
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        assert!(source.latest_release().is_ok());
        // If the headers do not match, the mock does not match and it fails here.
        _m.assert();
    }

    /// A repository with no release at all gives 404. It is returned as an error and the upper layer
    /// swallows it.
    #[test]
    fn fails_when_no_release_exists() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .with_status(404)
            .with_body(r#"{"message":"Not Found"}"#)
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        assert!(source.latest_release().is_err());
    }

    /// The failure wording lives in the catalog; the status stays in the diagnostic token.
    #[test]
    fn update_check_failures_use_the_catalog_sentence() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .with_status(404)
            .with_body(r#"{"message":"Not Found"}"#)
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        let err = source.latest_release().expect_err("404 is a failure");
        let AppError::Unknown(ErrorDetail::Localized { key, args }) = err else {
            panic!("expected Unknown(Localized)");
        };
        let expected_key = ErrorDetail::key("error-detail-update-check-failed").to_string();
        assert_eq!(key, expected_key);
        assert!(
            args.iter()
                .any(|(name, value)| *name == "detail" && value.to_string().contains("404")),
            "{args:?}"
        );
    }

    /// Rate limiting (403) is also treated as an error.
    #[test]
    fn fails_on_rate_limit() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .with_status(403)
            .with_body(r#"{"message":"API rate limit exceeded"}"#)
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        assert!(source.latest_release().is_err());
    }

    #[test]
    fn fails_on_unexpected_body() {
        let mut server = Server::new();
        let _m = server
            .mock("GET", LATEST_PATH)
            .with_status(200)
            .with_body("<html>not json</html>")
            .create();

        let source = GitHubReleaseSource::with_api_base(server.url());
        assert!(source.latest_release().is_err());
    }

    /// Even if the base URL ends with a slash, the path does not get doubled.
    #[test]
    fn builds_url_without_double_slash() {
        let source = GitHubReleaseSource::with_api_base("https://api.example.test/");
        assert_eq!(
            source.latest_release_url(),
            "https://api.example.test/repos/kodamanaoki/nextfiler/releases/latest"
        );
    }
}
