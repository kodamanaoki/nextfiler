//! GitHub Releases から最新リリースを取得する [`ReleaseSource`] 実装（#803）。
//!
//! 通信先は `https://api.github.com/repos/kodamanaoki/nextfiler/releases/latest` の 1 本だけ。
//! 認証は不要（public リポジトリの匿名 API）で、送るのは User-Agent と Accept のみ。
//! `/releases/latest` は draft / prerelease を除いた最新の安定版を返す。
//!
//! [`ReleaseSource::latest_release`] は同期メソッドなので、既存のクラウド FS と同じく
//! [`block_on_async`] で非同期 reqwest を橋渡しする。**UI スレッドから呼ばないこと**
//! （呼び出し側が背景スレッドで実行し、結果を `AppMessage` で UI へ渡す）。

use crate::domain::error::AppError;
use crate::domain::update_check::{ReleaseInfo, ReleaseSource};
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::http_client;
use serde::Deserialize;
use std::time::Duration;

/// 既定の API ベース URL。テストのみ [`GitHubReleaseSource::with_api_base`] で差し替える。
const DEFAULT_API_BASE: &str = "https://api.github.com";
/// 更新を確認する対象リポジトリ（`owner/repo`）。
///
/// バージョン情報ダイアログ（#1183）が案内する URL と同じリポジトリでなければならないので、
/// あちらのテストから参照できるよう公開している。
pub(crate) const REPO: &str = "kodamanaoki/nextfiler";
/// 応答を待つ上限。起動直後の背景スレッドなので UI は止まらないが、無限に待たせない。
const TIMEOUT_SECS: u64 = 10;

/// `/releases/latest` の応答のうち使うフィールドだけを拾う。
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

    /// API ベース URL を差し替えて生成する（テストでモックサーバーへ向けるため）。
    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        http_client::ensure_crypto_provider();
        // GitHub API は User-Agent 必須（無いと 403）。バージョンを載せておく。
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(TIMEOUT_SECS))
            .user_agent(concat!("nextfiler/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|e| {
                // builder が失敗しても更新チェックだけのために起動を諦める必要はない。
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
    /// 失敗はすべて [`AppError::Unknown`] に丸める。呼び出し側（`update_check_service`）は
    /// 内容で分岐せずログへ落とすだけなので、種別を作り分ける意味がない。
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
                    AppError::Unknown(format!("update check request failed: {e}").into())
                })?;

            let status = response.status();
            if !status.is_success() {
                // 未リリース（404）・レート制限（403）もここに来る。
                return Err(AppError::Unknown(
                    format!("update check returned HTTP {status}").into(),
                ));
            }

            response.json::<LatestRelease>().await.map_err(|e| {
                AppError::Unknown(format!("update check response was invalid: {e}").into())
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

    /// GitHub API は User-Agent 必須。付けないと 403 になるので送信を固定する。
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
        // ヘッダーが一致しなければモックにマッチせずここで落ちる。
        _m.assert();
    }

    /// リリースが 1 件も無いリポジトリは 404。エラーとして返し、上位が握りつぶす。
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

    /// レート制限（403）もエラー扱い。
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

    /// ベース URL 末尾のスラッシュがあってもパスが二重にならない。
    #[test]
    fn builds_url_without_double_slash() {
        let source = GitHubReleaseSource::with_api_base("https://api.example.test/");
        assert_eq!(
            source.latest_release_url(),
            "https://api.example.test/repos/kodamanaoki/nextfiler/releases/latest"
        );
    }
}
