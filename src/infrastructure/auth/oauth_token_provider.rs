use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider};
use crate::domain::error::AppError;
use base64::Engine;
use rand::Rng;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub struct OAuthTokenProvider;

impl OAuthTokenProvider {
    pub fn new() -> Self {
        Self
    }

    /// PKCE code_verifier (43-128文字のランダム文字列) を生成
    fn generate_code_verifier() -> String {
        let mut rng = rand::rng();
        let bytes: Vec<u8> = (0..32).map(|_| rng.random::<u8>()).collect();
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// code_verifier から S256 code_challenge を生成
    fn generate_code_challenge(verifier: &str) -> String {
        let hash = Sha256::digest(verifier.as_bytes());
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hash)
    }

    fn extract_code_from_request(request: &str) -> Result<String, AppError> {
        // GET /?code=AUTH_CODE&... の形式からcodeパラメータを抽出
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let url = url::Url::parse(&format!("http://localhost{}", path))
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;

        url.query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.to_string())
            .ok_or_else(|| {
                // error パラメータの確認
                let error = url
                    .query_pairs()
                    .find(|(k, _)| k == "error_description")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_else(|| "authorization code not found".to_string());
                AppError::AuthenticationError(error)
            })
    }

    /// authorization_code をトークンに交換
    async fn exchange_code_for_token(
        config: &AuthConfig,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> Result<AuthToken, AppError> {
        let token_url = format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
            config.tenant_id
        );

        let client = reqwest::Client::new();
        let params = [
            ("client_id", config.client_id.as_str()),
            ("scope", &config.scopes.join(" ")),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
            ("code_verifier", code_verifier),
        ];

        let response = client
            .post(&token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(AppError::AuthenticationError(format!(
                "{}: {}",
                error, desc
            )));
        }

        let expires_in = json
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);

        Ok(AuthToken {
            access_token: json["access_token"].as_str().unwrap_or("").to_string(),
            refresh_token: json
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(String::from),
            expires_at: Some(SystemTime::now() + Duration::from_secs(expires_in)),
            user_display_name: None,
            user_email: None,
        })
    }

    /// ShellExecuteW でブラウザを開く
    fn open_browser(url: &str) -> Result<(), AppError> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;

        let url_wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let open_wide: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();

        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(open_wide.as_ptr()),
                PCWSTR(url_wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };

        if result.0 as usize <= 32 {
            Err(AppError::AuthenticationError(
                "ブラウザの起動に失敗しました".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    /// refresh_token でトークンを更新
    async fn refresh_token_async(
        config: &AuthConfig,
        refresh_token: &str,
    ) -> Result<AuthToken, AppError> {
        let token_url = format!(
            "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
            config.tenant_id
        );
        let client = reqwest::Client::new();
        let params = [
            ("client_id", config.client_id.as_str()),
            ("scope", &config.scopes.join(" ")),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ];
        let response = client
            .post(&token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(AppError::AuthenticationError(format!(
                "{}: {}",
                error, desc
            )));
        }

        let expires_in = json
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);
        Ok(AuthToken {
            access_token: json["access_token"].as_str().unwrap_or("").to_string(),
            refresh_token: json
                .get("refresh_token")
                .and_then(|v| v.as_str())
                .map(String::from),
            expires_at: Some(SystemTime::now() + Duration::from_secs(expires_in)),
            user_display_name: None,
            user_email: None,
        })
    }
}

impl AuthTokenProvider for OAuthTokenProvider {
    fn login(&self, config: &AuthConfig, _parent: Option<isize>) -> Result<AuthToken, AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(async {
            let verifier = Self::generate_code_verifier();
            let challenge = Self::generate_code_challenge(&verifier);

            // 1. ローカルサーバー起動（ポート取得のため先に起動）
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
            let port = listener
                .local_addr()
                .map_err(|e| AppError::AuthenticationError(e.to_string()))?
                .port();
            let redirect_uri = format!("http://localhost:{}", port);

            // 2. 認証URLを構築してブラウザを開く
            let auth_url = format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize?\
                 client_id={}&response_type=code&redirect_uri={}&scope={}\
                 &code_challenge={}&code_challenge_method=S256",
                config.tenant_id,
                config.client_id,
                urlencoding::encode(&redirect_uri),
                urlencoding::encode(&config.scopes.join(" ")),
                challenge
            );
            Self::open_browser(&auth_url)?;

            // 3. コールバック待機（120秒タイムアウト）
            let accept = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
                let mut buf = vec![0u8; 4096];
                let n = stream
                    .read(&mut buf)
                    .await
                    .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
                let request = String::from_utf8_lossy(&buf[..n]);
                let code = Self::extract_code_from_request(&request)?;
                let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                    <html><body><h2>認証完了。このタブを閉じてください。</h2></body></html>";
                let _ = stream.write_all(html.as_bytes()).await;
                Ok::<String, AppError>(code)
            };

            let code = tokio::time::timeout(std::time::Duration::from_secs(120), accept)
                .await
                .map_err(|_| AppError::AuthenticationError("タイムアウト".to_string()))??;

            // 4. トークン交換
            Self::exchange_code_for_token(config, &code, &verifier, &redirect_uri).await
        })
    }

    fn refresh(&self, config: &AuthConfig, refresh_token: &str) -> Result<AuthToken, AppError> {
        let rt = tokio::runtime::Handle::current();
        rt.block_on(Self::refresh_token_async(config, refresh_token))
    }
}
