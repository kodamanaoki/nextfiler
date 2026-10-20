use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::auth::oauth_callback_page::{self, CallbackOutcome};
use base64::Engine;
use rand::RngExt;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};

/// pCloud のトークンフローの待ち受け（#2534）。アプリ登録の Redirect URI
/// `http://localhost:48486` と完全一致させる。
const PCLOUD_CALLBACK_PORT: u16 = 48486;
const PCLOUD_CALLBACK_ADDR: &str = "127.0.0.1:48486";
/// トークンフローの受け口で、接続 1 本の読み取りを待つ上限（[`OAuthTokenProvider::serve_implicit_connection`]）。
const IMPLICIT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// トークンフローで届いた接続 1 本の分類（[`OAuthTokenProvider::classify_implicit_request`]）。
#[derive(Debug, PartialEq, Eq)]
enum ImplicitRequest {
    /// リダイレクト直後。中継ページを返して受け付けを続ける。
    Relay,
    /// 認可応答ではない（`/favicon.ico` など）。404 を返して受け付けを続ける。
    Ignore,
    /// 認可応答。結果が決まった。
    Done(CallbackOutcome),
}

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

    /// コールバックの HTTP リクエスト 1 本を解釈する。
    ///
    /// **`Result` を返さない**のが要点（#1659）。起票時これは
    /// `Result<String, AppError>` で、呼び出し側が `?` で抜けると `write_all` に到達
    /// しないまま `stream` が drop され、ブラウザーは空応答を受け取って「このページは
    /// 動作していません」の類を出していた。全域関数にすれば「返す物が無い」状態を
    /// そもそも表せず、[`CallbackOutcome`] のどれかには必ずページが対応する
    /// （`oauth_callback_page::response_for` の `match` は網羅）。
    fn interpret_callback(request: &str) -> CallbackOutcome {
        // GET /?code=AUTH_CODE&... の形式からパラメーターを取り出す
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let url = match url::Url::parse(&format!("http://localhost{}", path)) {
            Ok(url) => url,
            Err(e) => return CallbackOutcome::Failed(e.to_string()),
        };
        let param = |name: &str| {
            url.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.to_string())
        };

        if let Some(code) = param("code") {
            return CallbackOutcome::Success(code);
        }
        // 同意画面での拒否・キャンセル。`access_denied` は RFC 6749 §4.1.2.1 の認可エラー
        // 応答で定義された値で、Microsoft / Google / Dropbox / Box いずれもこれを返す。
        // 利用者自身の意思による正常な操作なので、失敗とは別に扱う。
        if param("error").as_deref() == Some("access_denied") {
            return CallbackOutcome::Denied;
        }
        // `error_description` が無いサービスもあるので `error` を次点に見る。どちらも
        // 無ければコードが単に入っていない（リクエストが認可応答ですらない場合を含む）。
        CallbackOutcome::Failed(
            param("error_description")
                .or_else(|| param("error"))
                .unwrap_or_else(|| "authorization code not found".to_string()),
        )
    }

    /// 解釈結果をアプリ側のエラー型へ写す。
    ///
    /// 拒否だけ `AuthenticationCancelled` にするのは、`severity()` が `Notice`
    /// （情報トースト）で、`AuthenticationError` の `Blocking`（モーダル）と surface が
    /// 違うから。利用者が自分で押した「拒否」にモーダルを出すのは筋が悪い。
    fn outcome_into_result(outcome: CallbackOutcome) -> Result<String, AppError> {
        match outcome {
            CallbackOutcome::Success(code) => Ok(code),
            CallbackOutcome::Denied => Err(AppError::AuthenticationCancelled),
            CallbackOutcome::Failed(detail) => Err(AppError::AuthenticationError(detail.into())),
        }
    }

    /// コールバックの接続 1 本を処理する。**必ずブラウザーへページを返してから**結果を返す。
    ///
    /// この関数に**書き込みより前の `?` は 1 つも無い**。読み取りの失敗すら
    /// [`CallbackOutcome::Failed`] へ畳んでから書きにいく（相手が壊れていれば書き込みも
    /// 失敗するだけで、害は無い）。#1659 の退行はまさに「書く前に抜ける」形なので、
    /// ここへ早期 `return` を足さないこと——`tests` のソケット越しのテストが落とす。
    async fn serve_callback(stream: &mut tokio::net::TcpStream) -> Result<String, AppError> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut buf = vec![0u8; 4096];
        let outcome = match stream.read(&mut buf).await {
            Ok(n) => Self::interpret_callback(&String::from_utf8_lossy(&buf[..n])),
            Err(e) => CallbackOutcome::Failed(e.to_string()),
        };
        let _ = stream
            .write_all(oauth_callback_page::response_for(&outcome).as_bytes())
            .await;
        let _ = stream.flush().await;
        Self::outcome_into_result(outcome)
    }

    /// トークン（implicit）フローで届いた接続 1 本を分類する（pCloud、#2534）。
    ///
    /// - クエリの無い `/` … リダイレクト直後。トークンはフラグメントにあってまだ届いていない
    ///   ので、中継ページを返して `/cb` へ読み直させる（[`ImplicitRequest::Relay`]）。
    /// - `/cb`、またはクエリ付きの `/` … 認可応答。ここで結果が決まる。
    ///   後者はフラグメントでなくクエリでエラーを返すサービスのための受け口。
    /// - それ以外（`/favicon.ico` など）… 認可応答ではない。受け付けを続ける。
    ///
    /// **`state` が一致しないトークンは失敗にする。** 待ち受け中のポートへ別の誰かが
    /// トークンを送り込めば、他人のアカウントを自分のものとして保存させられる（RFC 6749 §10.12
    /// の CSRF）。拒否・エラーの応答は何も保存しないので `state` を問わない。
    fn classify_implicit_request(request: &str, expected_state: &str) -> ImplicitRequest {
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("");
        let url = match url::Url::parse(&format!("http://localhost{}", path)) {
            Ok(url) => url,
            Err(e) => return ImplicitRequest::Done(CallbackOutcome::Failed(e.to_string())),
        };
        match url.path() {
            "/" if url.query().is_none() => return ImplicitRequest::Relay,
            "/" | "/cb" => {}
            _ => return ImplicitRequest::Ignore,
        }
        let param = |name: &str| {
            url.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.to_string())
        };
        if let Some(token) = param("access_token") {
            if param("state").as_deref() != Some(expected_state) {
                return ImplicitRequest::Done(CallbackOutcome::Failed(
                    "state mismatch".to_string(),
                ));
            }
            return ImplicitRequest::Done(CallbackOutcome::Success(token));
        }
        if param("error").as_deref() == Some("access_denied") {
            return ImplicitRequest::Done(CallbackOutcome::Denied);
        }
        ImplicitRequest::Done(CallbackOutcome::Failed(
            param("error_description")
                .or_else(|| param("error"))
                .unwrap_or_else(|| "access token not found".to_string()),
        ))
    }

    /// トークンフローの接続 1 本を処理する。結果が決まった接続でだけ `Some` を返す。
    ///
    /// [`serve_callback`](Self::serve_callback) と同じく、**どの分類でもブラウザーへ応答を
    /// 書いてから**抜ける（書き込みより前の `?` は無い）。
    async fn serve_implicit_connection(
        stream: &mut tokio::net::TcpStream,
        expected_state: &str,
    ) -> Option<Result<String, AppError>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut buf = vec![0u8; 4096];
        // 接続ごとに読み取りの締切を掛ける。ブラウザーは事前接続（preconnect）で空のソケットを
        // 開いたまま持つことがあり、接続を 1 本ずつ順に処理するこの受け口では、その読み取りで
        // 止まると後ろの `/cb` が全体の締切まで待たされる。締切切れは「認可応答でない」扱いで
        // 次の接続へ進む。
        let request = match tokio::time::timeout(IMPLICIT_READ_TIMEOUT, stream.read(&mut buf)).await
        {
            Ok(Ok(n)) => {
                Self::classify_implicit_request(&String::from_utf8_lossy(&buf[..n]), expected_state)
            }
            Ok(Err(e)) => ImplicitRequest::Done(CallbackOutcome::Failed(e.to_string())),
            Err(_) => return None,
        };
        let (response, result) = match request {
            ImplicitRequest::Relay => (oauth_callback_page::relay_response(), None),
            ImplicitRequest::Ignore => (oauth_callback_page::not_found_response(), None),
            ImplicitRequest::Done(outcome) => (
                oauth_callback_page::response_for(&outcome),
                Some(Self::outcome_into_result(outcome)),
            ),
        };
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.flush().await;
        result
    }

    /// 認可応答が来るまで接続を受け続け、トークンを返す（pCloud、#2534）。
    ///
    /// 認可コードフローは接続 1 本で終わるが、トークンフローは「リダイレクト（`/`）→ 中継
    /// ページの読み直し（`/cb`）」の 2 本が要り、その合間にブラウザーが `/favicon.ico` を
    /// 取りに来ることもある。締切は呼び出し側が外から掛ける。
    async fn await_implicit_token(
        listener: &tokio::net::TcpListener,
        expected_state: &str,
    ) -> Result<String, AppError> {
        loop {
            let (mut stream, _) = listener
                .accept()
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            if let Some(result) = Self::serve_implicit_connection(&mut stream, expected_state).await
            {
                return result;
            }
        }
    }

    /// pCloud のログイン（トークンフロー、#2534）。
    ///
    /// 認可コードの交換（`oauth2_token`）は `client_secret` を要し PKCE も無いので使えない。
    /// トークンフローなら `client_id` だけで完結する。リダイレクト URI はアプリ登録と完全一致
    /// させる必要があるのでポートは固定（48484 Dropbox / 48485 Box の次）。
    ///
    /// 応答の `hostname`（`api` / `eapi`）は**保存しない**。トークンにサービス固有の欄を
    /// 足さずに済むよう、FS 側が `userinfo` を両ホストへ試してリージョンを決める
    /// （[`PCLOUD_API_HOSTS`](crate::domain::auth::PCLOUD_API_HOSTS)）。
    async fn login_pcloud(config: &AuthConfig) -> Result<AuthToken, AppError> {
        let listener = tokio::net::TcpListener::bind(PCLOUD_CALLBACK_ADDR)
            .await
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let redirect_uri = format!("http://localhost:{}", PCLOUD_CALLBACK_PORT);
        let state = Self::generate_code_verifier();
        let auth_url = format!(
            "{}?client_id={}&response_type=token&redirect_uri={}&state={}",
            Self::auth_endpoint_url(config),
            urlencoding::encode(&config.client_id),
            urlencoding::encode(&redirect_uri),
            state,
        );
        Self::open_browser(&auth_url)?;

        let access_token = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            Self::await_implicit_token(&listener, &state),
        )
        .await
        .map_err(|_| {
            AppError::AuthenticationError(ErrorDetail::key("error-detail-auth-timeout"))
        })??;

        let mut token = AuthToken {
            access_token,
            refresh_token: None,
            expires_at: Some(SystemTime::now() + crate::domain::auth::PCLOUD_TOKEN_LIFETIME),
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };
        if let Ok((name, email, org)) =
            Self::fetch_user_info(&config.service_type, &token.access_token).await
        {
            token.user_display_name = name;
            token.user_email = email;
            token.organization_name = org;
        }
        Ok(token)
    }

    /// pCloud `userinfo` からメールアドレスを取得する。
    ///
    /// アカウントのリージョンが分からないので両ホストへ順に投げる。他方のホストは
    /// `result: 2094` を返すので、`result: 0` のほうを採る。どちらも駄目なら空で返す
    /// （ユーザー情報はトークンの有効性と無関係）。
    async fn fetch_pcloud_user_info(
        access_token: &str,
    ) -> Result<(Option<String>, Option<String>, Option<String>), AppError> {
        let client = crate::infrastructure::http_client::new_client();
        for host in crate::domain::auth::PCLOUD_API_HOSTS {
            let response = client
                .get(format!("https://{host}/userinfo"))
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
            let Ok(json) = response.json::<serde_json::Value>().await else {
                continue;
            };
            if json.get("result").and_then(|v| v.as_u64()) == Some(0) {
                let email = json.get("email").and_then(|v| v.as_str()).map(String::from);
                return Ok((None, email, None));
            }
        }
        Ok((None, None, None))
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
            ServiceType::PCloud => "https://my.pcloud.com/oauth2/authorize".to_string(),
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
            ServiceType::PCloud => Self::fetch_pcloud_user_info(access_token).await,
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
            // pCloud は認可コードフローを使えない（secret 必須・PKCE 無し）ので別経路。
            if config.service_type == ServiceType::PCloud {
                return Self::login_pcloud(config).await;
            }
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
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
                // 接続できた後は、成功・拒否・失敗のいずれでも必ずページを返す（#1659）。
                Self::serve_callback(&mut stream).await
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

    // -----------------------------------------------------------------------
    // コールバックの解釈と応答（#1659）
    // -----------------------------------------------------------------------

    /// ブラウザーが送ってくる形のリクエスト。
    fn get_request(query: &str) -> String {
        format!("GET /{query} HTTP/1.1\r\nHost: localhost\r\n\r\n")
    }

    #[test]
    fn a_callback_with_a_code_is_a_success() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&get_request("?code=AUTH_CODE&state=x")),
            CallbackOutcome::Success("AUTH_CODE".to_string())
        );
    }

    /// 同意画面での拒否・キャンセル。**失敗と混ぜない**（surface が違う）。
    #[test]
    fn a_declined_consent_is_told_apart_from_a_failure() {
        let request = get_request("?error=access_denied&error_description=The+user+denied");
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&request),
            CallbackOutcome::Denied
        );
    }

    /// サービス側のエラーは失敗。`error_description` を詳細として持つ。
    #[test]
    fn a_provider_error_is_a_failure_carrying_its_description() {
        let request = get_request("?error=server_error&error_description=boom");
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&request),
            CallbackOutcome::Failed("boom".to_string())
        );
    }

    /// `error_description` を返さないサービスでも、`error` の値が詳細として残ること。
    ///
    /// 起票時の実装は `error_description` しか見ておらず、この形は
    /// 「authorization code not found」に化けて原因が消えていた。
    #[test]
    fn a_provider_error_without_a_description_still_names_the_error() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&get_request("?error=temporarily_unavailable")),
            CallbackOutcome::Failed("temporarily_unavailable".to_string())
        );
    }

    /// 認可応答ですらないリクエスト（コードも `error` も無い）。
    #[test]
    fn a_callback_without_a_code_is_a_failure() {
        assert_eq!(
            OAuthTokenProvider::interpret_callback(&get_request("")),
            CallbackOutcome::Failed("authorization code not found".to_string())
        );
    }

    /// 拒否だけが `AuthenticationCancelled`（`Notice`）になること。
    ///
    /// 利用者が自分で押した「拒否」にブロッキングのモーダルを出さないための写像で、
    /// アプリ側の見え方はここで決まる。
    #[test]
    fn only_a_declined_consent_maps_to_the_cancelled_error() {
        use crate::domain::error::ErrorSeverity;

        let cancelled = OAuthTokenProvider::outcome_into_result(CallbackOutcome::Denied)
            .expect_err("拒否はエラーとして返るはず");
        assert!(matches!(cancelled, AppError::AuthenticationCancelled));
        assert_eq!(
            cancelled.severity(),
            ErrorSeverity::Notice,
            "拒否は情報トーストであるべき（モーダルにしない）"
        );

        let failed =
            OAuthTokenProvider::outcome_into_result(CallbackOutcome::Failed("boom".to_string()))
                .expect_err("失敗はエラーとして返るはず");
        assert!(matches!(failed, AppError::AuthenticationError(_)));

        assert_eq!(
            OAuthTokenProvider::outcome_into_result(CallbackOutcome::Success("c".to_string()))
                .expect("成功はコードを返すはず"),
            "c"
        );
    }

    /// **ソケット越しに、失敗経路でもブラウザーがページを受け取ること**（#1659 の本題）。
    ///
    /// 起票時の実装は認可コードを取り出せないと `?` で抜け、`write_all` に到達しないまま
    /// `stream` を drop していた。ブラウザーは空応答を受け取り「このページは動作していません」
    /// の類を出す。**純粋関数のテストではこの形を捕まえられない**——ページが在ることと、
    /// それがソケットへ書かれることは別の話なので、実際に読み側を置いて確かめる。
    ///
    /// `serve_callback` に書き込みより前の早期 `return` を足すと、ここが赤くなる。
    #[tokio::test]
    async fn every_outcome_reaches_the_browser_over_the_socket() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // (送るクエリ, 期待する結果) — 成功・拒否・失敗を 1 本ずつ通す。
        let cases = [
            ("?code=AUTH_CODE", Ok("AUTH_CODE".to_string())),
            ("?error=access_denied", Err("cancelled")),
            ("?error=server_error&error_description=boom", Err("error")),
        ];

        for (query, expected) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("ループバックに bind できるはず");
            let addr = listener.local_addr().expect("アドレスが取れるはず");

            // 利用者のブラウザー役。リクエストを送り、返ってきたものを最後まで読む。
            let browser = tokio::spawn(async move {
                let mut client = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("接続できるはず");
                client
                    .write_all(get_request(query).as_bytes())
                    .await
                    .expect("リクエストを送れるはず");
                let mut received = String::new();
                client
                    .read_to_string(&mut received)
                    .await
                    .expect("応答を読めるはず");
                received
            });

            let (mut stream, _) = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, listener.accept())
                .await
                .expect("コールバックの接続が来るはず")
                .expect("accept できるはず");
            let result = OAuthTokenProvider::serve_callback(&mut stream).await;
            // 相手が EOF を読めるように、こちら側を先に閉じる。
            drop(stream);

            let received = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
                .await
                .expect("ブラウザー役が応答を読み終えるはず")
                .expect("ブラウザー役が panic した");

            assert!(
                received.starts_with("HTTP/1.1 200 OK\r\n"),
                "{query}: ブラウザーが応答を受け取っていない（起票時の現象）: {received:?}"
            );
            assert!(
                received.contains("<!DOCTYPE html>") && received.trim_end().ends_with("</html>"),
                "{query}: 本文が最後まで届いていない: {received:?}"
            );

            match expected {
                Ok(code) => assert_eq!(result.expect("成功するはず"), code, "{query}"),
                Err("cancelled") => assert!(
                    matches!(result, Err(AppError::AuthenticationCancelled)),
                    "{query}: 拒否が {result:?} になっている"
                ),
                Err(_) => assert!(
                    matches!(result, Err(AppError::AuthenticationError(_))),
                    "{query}: 失敗が {result:?} になっている"
                ),
            }
        }
    }

    // -----------------------------------------------------------------------
    // トークン（implicit）フロー（pCloud、#2534）
    // -----------------------------------------------------------------------

    fn get_path(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: localhost:48486\r\n\r\n")
    }

    /// リダイレクト直後の `/` には中継ページを返し、受け付けを続けること。
    ///
    /// トークンはフラグメントにあってサーバーへ届かない。ここで結果を決めてしまうと
    /// （認可コードフローと同じ 1 本で終わる形）、トークンを読む前に「失敗」になる。
    #[test]
    fn the_redirect_without_a_query_is_relayed() {
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/"), "S"),
            ImplicitRequest::Relay
        );
        let page = oauth_callback_page::relay_response();
        assert!(
            page.contains("location.replace('/cb?' + location.hash.slice(1))"),
            "中継ページがフラグメントを /cb のクエリへ移していない: {page}"
        );
    }

    /// 中継後の `/cb` でトークンと `state` を読むこと。
    #[test]
    fn the_relayed_request_carries_the_token() {
        let request = get_path(
            "/cb?access_token=TOKEN&token_type=bearer&userid=1&state=S&locationid=1&hostname=api.pcloud.com",
        );
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&request, "S"),
            ImplicitRequest::Done(CallbackOutcome::Success("TOKEN".to_string()))
        );
    }

    /// `state` が違う（または無い）トークンは受け取らないこと。
    ///
    /// 待ち受け中のポートへ第三者のトークンを送り込まれると、他人のアカウントを
    /// 自分のものとして保存してしまう。
    #[test]
    fn a_token_with_a_foreign_state_is_rejected() {
        for path in [
            "/cb?access_token=TOKEN&state=OTHER",
            "/cb?access_token=TOKEN",
        ] {
            assert_eq!(
                OAuthTokenProvider::classify_implicit_request(&get_path(path), "S"),
                ImplicitRequest::Done(CallbackOutcome::Failed("state mismatch".to_string())),
                "{path}"
            );
        }
    }

    /// 拒否は拒否として、トークンの無い中継はトークン無しの失敗として決着すること。
    ///
    /// 中継ページは**必ず** `/cb` へ読み直すので、フラグメントが空でも受け付けは終わる
    /// （締切まで待たせない）。
    #[test]
    fn the_relayed_request_settles_without_a_token() {
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(
                &get_path("/cb?error=access_denied"),
                "S"
            ),
            ImplicitRequest::Done(CallbackOutcome::Denied)
        );
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/cb?"), "S"),
            ImplicitRequest::Done(CallbackOutcome::Failed(
                "access token not found".to_string()
            ))
        );
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/?error=access_denied"), "S"),
            ImplicitRequest::Done(CallbackOutcome::Denied),
            "クエリでエラーを返すサービスも受ける"
        );
    }

    /// 認可応答でないリクエストは無視して受け付けを続けること。
    #[test]
    fn unrelated_requests_are_ignored() {
        assert_eq!(
            OAuthTokenProvider::classify_implicit_request(&get_path("/favicon.ico"), "S"),
            ImplicitRequest::Ignore
        );
    }

    /// **ソケット越しに**、`/favicon.ico` → `/` → `/cb?…` の 3 本を順に受けてトークンを返すこと。
    ///
    /// 受け付けを 1 本で打ち切る実装（認可コードフローと同じ形）だと最初の `/favicon.ico` か
    /// `/` で決着してしまい、ここが赤くなる。各接続に応答が書かれることも見る。
    #[tokio::test]
    async fn the_implicit_flow_accepts_until_the_token_arrives() {
        use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("ループバックに bind できるはず");
        let addr = listener.local_addr().expect("アドレスが取れるはず");

        let browser = tokio::spawn(async move {
            let mut responses = Vec::new();
            for path in ["/favicon.ico", "/", "/cb?access_token=TOKEN&state=S"] {
                let mut client = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("接続できるはず");
                client
                    .write_all(get_path(path).as_bytes())
                    .await
                    .expect("リクエストを送れるはず");
                let mut received = String::new();
                client
                    .read_to_string(&mut received)
                    .await
                    .expect("応答を読めるはず");
                responses.push(received);
            }
            responses
        });

        let result = tokio::time::timeout(
            ASYNC_RESULT_TIMEOUT,
            OAuthTokenProvider::await_implicit_token(&listener, "S"),
        )
        .await
        .expect("3 本目で決着するはず");
        assert_eq!(result.expect("トークンを返すはず"), "TOKEN");

        let responses = tokio::time::timeout(ASYNC_RESULT_TIMEOUT, browser)
            .await
            .expect("ブラウザー役が読み終えるはず")
            .expect("ブラウザー役が panic した");
        assert!(
            responses[0].starts_with("HTTP/1.1 404"),
            "{:?}",
            responses[0]
        );
        assert!(
            responses[1].contains("location.replace"),
            "{:?}",
            responses[1]
        );
        assert!(
            responses[2].starts_with("HTTP/1.1 200 OK\r\n") && responses[2].contains("</html>"),
            "{:?}",
            responses[2]
        );
    }

    #[test]
    fn test_auth_endpoint_url_pcloud() {
        assert_eq!(
            OAuthTokenProvider::auth_endpoint_url(&AuthConfig::for_pcloud()),
            "https://my.pcloud.com/oauth2/authorize"
        );
    }
}
