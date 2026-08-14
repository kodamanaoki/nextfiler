use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType};
use crate::domain::error::{AppError, ErrorDetail};
use base64::Engine;
use rand::RngExt;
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
        // GET /?code=AUTH_CODE&... の形式からcodeパラメーターを抽出
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let url = url::Url::parse(&format!("http://localhost{}", path))
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        url.query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.to_string())
            .ok_or_else(|| {
                // error パラメーターの確認
                let error = url
                    .query_pairs()
                    .find(|(k, _)| k == "error_description")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_else(|| "authorization code not found".to_string());
                AppError::AuthenticationError(error.into())
            })
    }

    /// トークンエンドポイント URL を返す
    fn token_endpoint_url(config: &AuthConfig) -> String {
        match config.service_type {
            ServiceType::GoogleDrive => "https://oauth2.googleapis.com/token".to_string(),
            ServiceType::Dropbox => "https://api.dropboxapi.com/oauth2/token".to_string(),
            ServiceType::Box => "https://api.box.com/oauth2/token".to_string(),
            _ => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/token",
                config.tenant_segment()
            ),
        }
    }

    /// 認可エンドポイント URL を返す
    fn auth_endpoint_url(config: &AuthConfig) -> String {
        match config.service_type {
            ServiceType::GoogleDrive => "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            ServiceType::Dropbox => "https://www.dropbox.com/oauth2/authorize".to_string(),
            ServiceType::Box => "https://account.box.com/api/oauth2/authorize".to_string(),
            _ => format!(
                "https://login.microsoftonline.com/{}/oauth2/v2.0/authorize",
                config.tenant_segment()
            ),
        }
    }

    /// 認可コードフローで PKCE（code_challenge / code_verifier）を使うか。
    ///
    /// Box は PKCE 非対応（authorize に code_challenge パラメーターが定義されておらず、
    /// confidential client として client_secret で信頼を担保する）ため `false`。
    /// その他のサービスは PKCE を併用する。
    fn uses_pkce(config: &AuthConfig) -> bool {
        !matches!(config.service_type, ServiceType::Box)
    }

    /// authorization_code をトークンに交換
    async fn exchange_code_for_token(
        config: &AuthConfig,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> Result<AuthToken, AppError> {
        let token_url = Self::token_endpoint_url(config);

        let client = crate::infrastructure::http_client::new_client();
        let scope = config.scopes.join(" ");
        let mut params = vec![
            ("client_id", config.client_id.as_str()),
            ("scope", scope.as_str()),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ];
        // Box は PKCE 非対応のため code_verifier を送らない（送信は無害な見込みだが
        // 公式に検証保証がないため、ドキュメント挙動に合わせて省略する）。
        if Self::uses_pkce(config) {
            params.push(("code_verifier", code_verifier));
        }
        let secret_owned;
        if let Some(secret) = &config.client_secret {
            secret_owned = secret.clone();
            params.push(("client_secret", secret_owned.as_str()));
        }

        let response = client
            .post(&token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(AppError::AuthenticationError(
                format!("{}: {}", error, desc).into(),
            ));
        }

        let expires_in = json
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);

        let access_token = json["access_token"].as_str().unwrap_or("").to_string();
        let refresh_token = json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(String::from);
        let expires_at = Some(SystemTime::now() + Duration::from_secs(expires_in));

        let mut token = AuthToken {
            access_token,
            refresh_token,
            expires_at,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };

        // ユーザー情報を取得（失敗してもトークン自体は有効なので無視する）
        let user_info = Self::fetch_user_info(&config.service_type, &token.access_token).await;
        if let Ok((name, email, org)) = user_info {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }

        Ok(token)
    }

    /// サービス種別に応じたエンドポイントからユーザー情報を取得
    async fn fetch_user_info(
        service_type: &ServiceType,
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        match service_type {
            ServiceType::GoogleDrive => Self::fetch_google_user_info(access_token).await,
            ServiceType::Dropbox => Self::fetch_dropbox_user_info(access_token).await,
            ServiceType::Box => Self::fetch_box_user_info(access_token).await,
            _ => {
                Self::fetch_user_info_with_base("https://graph.microsoft.com/v1.0", access_token)
                    .await
            }
        }
    }

    /// Dropbox users/get_current_account エンドポイントからユーザー情報を取得
    async fn fetch_dropbox_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = crate::infrastructure::http_client::new_client();
        let response = client
            .post("https://api.dropboxapi.com/2/users/get_current_account")
            .bearer_auth(access_token)
            .header("Content-Type", "application/json")
            .body("null")
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json
            .get("name")
            .and_then(|v| v.get("display_name"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let email = json.get("email").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    /// Box `GET /2.0/users/me` エンドポイントからユーザー情報を取得
    async fn fetch_box_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = crate::infrastructure::http_client::new_client();
        let response = client
            .get("https://api.box.com/2.0/users/me?fields=name,login")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json.get("name").and_then(|v| v.as_str()).map(String::from);
        // Box の login がプライマリメールアドレス
        let email = json.get("login").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    /// Google OAuth2 userinfo エンドポイントからユーザー情報を取得
    async fn fetch_google_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = crate::infrastructure::http_client::new_client();
        let response = client
            .get("https://www.googleapis.com/oauth2/v2/userinfo")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let name = json.get("name").and_then(|v| v.as_str()).map(String::from);
        let email = json.get("email").and_then(|v| v.as_str()).map(String::from);

        Ok((name, email, None))
    }

    async fn fetch_user_info_with_base(
        base_url: &str,
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = crate::infrastructure::http_client::new_client();
        let url = format!(
            "{}/me?$select=displayName,mail,userPrincipalName,companyName",
            base_url
        );
        let response = client
            .get(&url)
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if !response.status().is_success() {
            return Ok((None, None, None));
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        let display_name = json
            .get("displayName")
            .and_then(|v| v.as_str())
            .map(String::from);
        let email = json
            .get("mail")
            .and_then(|v| v.as_str())
            .or_else(|| json.get("userPrincipalName").and_then(|v| v.as_str()))
            .map(String::from);
        let organization_name = json
            .get("companyName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);

        Ok((display_name, email, organization_name))
    }

    /// ShellExecuteW でブラウザーを開く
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
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-browser-launch-failed",
            )))
        } else {
            Ok(())
        }
    }

    /// refresh_token でトークンを更新
    async fn refresh_token_async(
        config: &AuthConfig,
        refresh_token: &str,
    ) -> Result<AuthToken, AppError> {
        let token_url = Self::token_endpoint_url(config);
        let mut token = Self::exchange_refresh_token(config, refresh_token, &token_url).await?;

        // ユーザー情報を取得（失敗してもトークン自体は有効なので無視する）
        let user_info = Self::fetch_user_info(&config.service_type, &token.access_token).await;
        if let Ok((name, email, org)) = user_info {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }

        Ok(token)
    }

    /// リフレッシュトークンを `token_url` で交換し、ユーザー情報を含まない AuthToken を返す。
    /// ユーザー情報の付与は呼び出し側で行う。token_url を引数に取ることで、テスト時に
    /// モックエンドポイントへ差し替え可能にしている。
    async fn exchange_refresh_token(
        config: &AuthConfig,
        refresh_token: &str,
        token_url: &str,
    ) -> Result<AuthToken, AppError> {
        let client = crate::infrastructure::http_client::new_client();
        let scope = config.scopes.join(" ");
        let mut params = vec![
            ("client_id", config.client_id.as_str()),
            ("scope", scope.as_str()),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ];
        let secret_owned;
        if let Some(secret) = &config.client_secret {
            secret_owned = secret.clone();
            params.push(("client_secret", secret_owned.as_str()));
        }
        let response = client
            .post(token_url)
            .form(&params)
            .send()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;

        if let Some(error) = json.get("error") {
            let desc = json
                .get("error_description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(AppError::AuthenticationError(
                format!("{}: {}", error, desc).into(),
            ));
        }

        let expires_in = json
            .get("expires_in")
            .and_then(|v| v.as_u64())
            .unwrap_or(3600);

        let access_token = json["access_token"].as_str().unwrap_or("").to_string();
        // Dropbox の refresh token grant はレスポンスに refresh_token を再返却しない。
        // レスポンスに無い場合は既存の refresh token を引き継ぐ（消すと次回更新・
        // 次回起動時の復元で再ログインが必須になる）。
        let new_refresh_token = json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or_else(|| Some(refresh_token.to_string()));
        let expires_at = Some(SystemTime::now() + Duration::from_secs(expires_in));

        Ok(AuthToken {
            access_token,
            refresh_token: new_refresh_token,
            expires_at,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        })
    }

    /// 非同期処理を、呼び出し元のランタイム種別に依存しない形で同期的に駆動する。
    ///
    /// `login` / `refresh` は同期 FS 呼び出しの深部（`block_on_async` の fallback で
    /// 生成される current-thread ランタイム上など、ambient なランタイムが multi-thread
    /// とは限らない文脈）からも呼ばれる。`tokio::task::block_in_place` は multi-thread
    /// ランタイム前提のため current-thread 上ではパニックする。これを避けるため、専用の
    /// OS スレッド上に独立した current-thread ランタイムを生成して `block_on` する。
    /// （`async_utils::block_on_async` の thread + 専用ランタイムパターンと同型）
    fn block_on_dedicated<F, T>(future: F) -> Result<T, AppError>
    where
        F: std::future::Future<Output = Result<T, AppError>> + Send,
        T: Send,
    {
        std::thread::scope(|s| {
            s.spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                rt.block_on(future)
            })
            .join()
            .map_err(|e| {
                let msg = e
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| e.downcast_ref::<String>().map(|s| s.as_str()))
                    .unwrap_or("<unknown panic>");
                AppError::AuthenticationError(format!("auth async thread panicked: {msg}").into())
            })?
        })
    }
}

impl AuthTokenProvider for OAuthTokenProvider {
    fn login(&self, config: &AuthConfig, _parent: Option<isize>) -> Result<AuthToken, AppError> {
        Self::block_on_dedicated(async {
            let verifier = Self::generate_code_verifier();
            let challenge = Self::generate_code_challenge(&verifier);

            // 1. ローカルサーバー起動（ポート取得のため先に起動）
            // Dropbox / Box は redirect_uri をポート含め完全一致で照合する（localhost の
            // ポート任意特例は無い）ため、固定ポートを使う。利用者は Developer Console に
            // 同じ redirect URI（http://localhost:<port>）を登録する必要がある。
            let bind_addr = match config.service_type {
                ServiceType::Dropbox => "127.0.0.1:48484",
                ServiceType::Box => "127.0.0.1:48485",
                _ => "127.0.0.1:0",
            };
            let listener = tokio::net::TcpListener::bind(bind_addr)
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            let port = listener
                .local_addr()
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?
                .port();
            let redirect_uri = format!("http://localhost:{}", port);

            // 2. 認証URLを構築してブラウザーを開く
            let extra_params = match config.service_type {
                ServiceType::GoogleDrive => "&access_type=offline&prompt=consent",
                ServiceType::Dropbox => "&token_access_type=offline",
                _ => "",
            };
            // Box は PKCE 非対応のため code_challenge を送らない。
            let pkce_params = if Self::uses_pkce(config) {
                format!("&code_challenge={}&code_challenge_method=S256", challenge)
            } else {
                String::new()
            };
            let auth_url = format!(
                "{}?\
                 client_id={}&response_type=code&redirect_uri={}&scope={}{}{}",
                Self::auth_endpoint_url(config),
                config.client_id,
                urlencoding::encode(&redirect_uri),
                urlencoding::encode(&config.scopes.join(" ")),
                pkce_params,
                extra_params
            );
            Self::open_browser(&auth_url)?;

            // 3. コールバック待機（120秒タイムアウト）
            let accept = async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
                let mut buf = vec![0u8; 4096];
                let n = stream
                    .read(&mut buf)
                    .await
                    .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
                let request = String::from_utf8_lossy(&buf[..n]);
                let code = Self::extract_code_from_request(&request)?;
                let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                    <html>\
                    <head><title>Authentication Complete</title></head>\
                    <body style=\"font-family: sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; margin: 0; background-color: #f3f4f6;\">\
                        <div style=\"text-align: center; padding: 2.5rem; background: white; border-radius: 12px; box-shadow: 0 10px 15px -3px rgba(0,0,0,0.1); max-width: 400px; width: 90%;\">\
                            <div style=\"color: #10b981; font-size: 4rem; line-height: 1; margin-bottom: 1rem;\">✓</div>\
                            <h2 style=\"color: #111827; margin-bottom: 0.5rem;\">認証が完了しました</h2>\
                            <p style=\"color: #4b5563; font-size: 1.1rem; line-height: 1.5;\">Nextfilerに戻ってください。<br>このタブは手動で閉じても安全です。</p>\
                            <script>setTimeout(function() { window.close(); }, 1500);</script>\
                        </div>\
                    </body>\
                    </html>";
                let _ = stream.write_all(html.as_bytes()).await;
                Ok::<String, AppError>(code)
            };

            let code = tokio::time::timeout(std::time::Duration::from_secs(120), accept)
                .await
                .map_err(|_| {
                    AppError::AuthenticationError(ErrorDetail::key("error-detail-auth-timeout"))
                })??;

            // 4. トークン交換
            Self::exchange_code_for_token(config, &code, &verifier, &redirect_uri).await
        })
    }

    fn refresh(&self, config: &AuthConfig, refresh_token: &str) -> Result<AuthToken, AppError> {
        Self::block_on_dedicated(Self::refresh_token_async(config, refresh_token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Server;

    fn google_test_config() -> AuthConfig {
        AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: vec!["scope-a".to_string()],
            service_type: ServiceType::GoogleDrive,
        }
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_parses_token() {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","refresh_token":"new-refresh","expires_in":1234}"#)
            .create_async()
            .await;

        let token = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
        )
        .await
        .unwrap();

        assert_eq!(token.access_token, "fresh-access");
        assert_eq!(token.refresh_token.as_deref(), Some("new-refresh"));
        // ユーザー情報の付与は呼び出し側の責務であり、ここでは行わない
        assert!(token.user_display_name.is_none());
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_keeps_old_refresh_when_absent() {
        // レスポンスに refresh_token が無い場合は既存値を引き継ぐ
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","expires_in":3600}"#)
            .create_async()
            .await;

        let token = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
        )
        .await
        .unwrap();

        assert_eq!(token.refresh_token.as_deref(), Some("old-refresh"));
    }

    #[tokio::test]
    async fn test_exchange_refresh_token_error_response() {
        let mut server = Server::new_async().await;
        let _m = server
            .mock("POST", "/token")
            .with_status(400)
            .with_header("content-type", "application/json")
            .with_body(r#"{"error":"invalid_grant","error_description":"expired"}"#)
            .create_async()
            .await;

        let err = OAuthTokenProvider::exchange_refresh_token(
            &google_test_config(),
            "old-refresh",
            &format!("{}/token", server.url()),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, AppError::AuthenticationError(_)));
    }

    #[test]
    fn test_refresh_drive_from_current_thread_runtime_does_not_panic() {
        // Issue #602 の回帰テスト。
        // セッション復元したクラウド FS のリフレッシュは、同期 FS 呼び出しの深部で
        // current-thread ランタイム上から駆動される。旧実装の block_in_place は
        // multi-thread ランタイム前提のためこの文脈でパニックしていた。
        // block_on_dedicated 化により、current-thread ランタイム内から駆動しても
        // パニックせず結果を返すことを保証する。
        let mut server = Server::new();
        let _m = server
            .mock("POST", "/token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(r#"{"access_token":"fresh-access","expires_in":3600}"#)
            .create();
        let token_url = format!("{}/token", server.url());
        let config = google_test_config();

        // 失敗していた呼び出し文脈を再現: current-thread ランタイムの block_on 内から駆動する
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt.block_on(async {
            OAuthTokenProvider::block_on_dedicated(OAuthTokenProvider::exchange_refresh_token(
                &config,
                "old-refresh",
                &token_url,
            ))
        });

        let token = result.expect("リフレッシュはパニックせず成功するべき");
        assert_eq!(token.access_token, "fresh-access");
    }

    #[tokio::test]
    async fn test_fetch_user_info_success() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .match_header("authorization", "Bearer test-token")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "mail": "test@example.com"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("test@example.com".to_string()));
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_upn_fallback() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "userPrincipalName": "upn@example.com"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("upn@example.com".to_string()));
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_error_graceful() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(401)
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, None);
        assert_eq!(email, None);
        assert_eq!(org, None);
    }

    #[tokio::test]
    async fn test_fetch_user_info_company_name() {
        let mut server = Server::new_async().await;
        let url = server.url();

        let _m = server
            .mock(
                "GET",
                "/me?$select=displayName,mail,userPrincipalName,companyName",
            )
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body(
                r#"{
                "displayName": "Test User",
                "mail": "test@contoso.com",
                "companyName": "Contoso"
            }"#,
            )
            .create_async()
            .await;

        let (name, email, org) = OAuthTokenProvider::fetch_user_info_with_base(&url, "test-token")
            .await
            .unwrap();

        assert_eq!(name, Some("Test User".to_string()));
        assert_eq!(email, Some("test@contoso.com".to_string()));
        assert_eq!(org, Some("Contoso".to_string()));
    }

    #[test]
    fn test_token_endpoint_url_sharepoint() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "contoso".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config),
            "https://login.microsoftonline.com/contoso/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_token_endpoint_url_onedrive_business() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "mybiz".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config),
            "https://login.microsoftonline.com/mybiz/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_token_endpoint_url_onedrive_personal_uses_consumers() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_onedrive_personal_uses_consumers() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&config),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize"
        );
    }

    #[test]
    fn test_token_endpoint_url_google_drive() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "unused".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        };
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&config),
            "https://oauth2.googleapis.com/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_google_drive() {
        use crate::domain::auth::ServiceType;
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "unused".to_string(),
            scopes: vec![],
            service_type: ServiceType::GoogleDrive,
        };
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&config),
            "https://accounts.google.com/o/oauth2/v2/auth"
        );
    }

    fn box_test_config() -> AuthConfig {
        AuthConfig::for_box(
            Some("box-client".to_string()),
            Some("box-secret".to_string()),
        )
    }

    #[test]
    fn test_token_endpoint_url_box() {
        assert_eq!(
            OAuthTokenProvider::token_endpoint_url(&box_test_config()),
            "https://api.box.com/oauth2/token"
        );
    }

    #[test]
    fn test_auth_endpoint_url_box() {
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&box_test_config()),
            "https://account.box.com/api/oauth2/authorize"
        );
    }

    #[test]
    fn test_box_does_not_use_pkce() {
        // Box は PKCE 非対応のため code_challenge / code_verifier を送らない
        assert!(!OAuthTokenProvider::uses_pkce(&box_test_config()));
    }

    #[test]
    fn test_non_box_services_use_pkce() {
        use crate::domain::auth::ServiceType;
        for st in [
            ServiceType::SharePoint,
            ServiceType::OneDriveBusiness,
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
        ] {
            let config = AuthConfig {
                client_id: "c".to_string(),
                client_secret: None,
                tenant_id: "t".to_string(),
                scopes: vec![],
                service_type: st,
            };
            assert!(OAuthTokenProvider::uses_pkce(&config));
        }
    }
}
