//! クラウド FS テスト用の認証スタブ。
//!
//! クラウド FS のテストは実 HTTP を mockito で受けるだけで、認証そのものは検証対象では
//! ない。それでも `FileSystem` の構築には `AuthService` が要るため、各 FS のテストが
//! 「固定トークンを返す `AuthTokenProvider`」と「何もしない `TokenStorage`」を
//! 個別に書いていた（#711 で本モジュールへ集約）。
//!
//! トークンのリフレッシュ自体を検証したいテストのために
//! [`RefreshingTokenProvider`] も用意している。「送信前の自動リフレッシュ」と
//! 「401 を受けてからの明示リフレッシュ」は初期トークンの有効期限で切り分かれるので、
//! 有効期限は呼び出し側が指定する（[`auth_service_refreshing`] 参照）。

use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::error::AppError;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// ログインすると常に同じアクセストークンを返す `AuthTokenProvider`。
///
/// 有効期限は 1 時間後なので [`AuthToken::needs_refresh`] は `false` になり、
/// `refresh` は呼ばれない（呼ばれたら意図しない経路なのでエラーにする）。
pub struct StaticTokenProvider {
    token: String,
}

impl StaticTokenProvider {
    pub fn new(token: &str) -> Self {
        Self {
            token: token.to_string(),
        }
    }
}

impl AuthTokenProvider for StaticTokenProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: self.token.clone(),
            refresh_token: None,
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }

    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Err(AppError::AuthenticationError(
            "StaticTokenProvider does not refresh".to_string().into(),
        ))
    }
}

/// 永続化しない `TokenStorage`。読み出しは常に「保存なし」。
pub struct NoopTokenStorage;

impl TokenStorage for NoopTokenStorage {
    fn save(&self, _token: &AuthToken) -> Result<(), AppError> {
        Ok(())
    }
    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        Ok(None)
    }
    fn clear(&self) -> Result<(), AppError> {
        Ok(())
    }
}

/// ログイン時は `initial_token`、リフレッシュ時は `refreshed_token` を返す
/// `AuthTokenProvider`。
///
/// `initial_ttl` は初期トークンの有効期限で、これが
/// [`AuthToken::needs_refresh`] の閾値（10 分）より短ければ送信前の自動リフレッシュが、
/// 長ければ「401 を受けてからの明示リフレッシュ」だけが走る。どちらを検証するかは
/// 呼び出し側の `initial_ttl` 次第。
pub struct RefreshingTokenProvider {
    initial_token: String,
    initial_ttl: Duration,
    refreshed_token: String,
}

impl RefreshingTokenProvider {
    pub fn new(initial_token: &str, initial_ttl: Duration, refreshed_token: &str) -> Self {
        Self {
            initial_token: initial_token.to_string(),
            initial_ttl,
            refreshed_token: refreshed_token.to_string(),
        }
    }
}

impl AuthTokenProvider for RefreshingTokenProvider {
    fn login(
        &self,
        _config: &AuthConfig,
        _parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: self.initial_token.clone(),
            // リフレッシュ経路に入るには refresh_token が要る。
            refresh_token: Some("refresh_token_value".to_string()),
            expires_at: Some(SystemTime::now() + self.initial_ttl),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }

    fn refresh(&self, _config: &AuthConfig, _refresh_token: &str) -> Result<AuthToken, AppError> {
        Ok(AuthToken {
            access_token: self.refreshed_token.clone(),
            refresh_token: Some("refresh_token_value2".to_string()),
            expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }
}

/// テスト用 `AuthConfig`。
///
/// `client_secret` を [`AuthConfig::is_ready`] の契約どおりに出し分けるのが要点で、
/// BYO 方式（Google Drive / Box）は `Some` でないと `start_login` が
/// `CredentialsNotConfigured` で落ち、Dropbox はパブリッククライアント＋PKCE のため
/// 実運用でも `None`（#613）。`tenant_id` / `scopes` はスタブの provider が読まないので
/// 固定値でよい。
fn test_auth_config(service_type: ServiceType) -> AuthConfig {
    let client_secret = match service_type {
        ServiceType::GoogleDrive | ServiceType::Box => Some("dummy_secret".to_string()),
        _ => None,
    };
    AuthConfig {
        client_id: "dummy".to_string(),
        client_secret,
        tenant_id: "dummy".to_string(),
        scopes: vec![],
        service_type,
    }
}

/// 任意のスタブ provider でログイン済みの `AuthService` を作る。
///
/// [`StaticTokenProvider`] / [`RefreshingTokenProvider`] で足りない一回限りのシナリオ
/// （リフレッシュトークンを持たない、など）はテスト側で provider を書き、これに渡す。
pub fn auth_service_with_provider(
    provider: Arc<dyn AuthTokenProvider>,
    service_type: ServiceType,
) -> Arc<AuthService> {
    let auth_service = Arc::new(AuthService::new(
        provider,
        Arc::new(NoopTokenStorage),
        test_auth_config(service_type),
    ));
    auth_service
        .start_login(None)
        .expect("スタブ provider でのログインは必ず成功する");
    auth_service
}

/// ログイン済みで、常に `token` を返す `AuthService`。
pub fn auth_service_with_token(token: &str, service_type: ServiceType) -> Arc<AuthService> {
    auth_service_with_provider(Arc::new(StaticTokenProvider::new(token)), service_type)
}

/// **ログインしていない**（トークンを持たない）`AuthService`。
///
/// 未認証時のエラー経路を検証するテスト用。
pub fn auth_service_logged_out(service_type: ServiceType) -> Arc<AuthService> {
    Arc::new(AuthService::new(
        Arc::new(StaticTokenProvider::new("unused")),
        Arc::new(NoopTokenStorage),
        test_auth_config(service_type),
    ))
}

/// ログイン済みで、リフレッシュすると `refreshed_token` に切り替わる `AuthService`。
///
/// `initial_ttl` の意味は [`RefreshingTokenProvider`] を参照。
pub fn auth_service_refreshing(
    initial_token: &str,
    initial_ttl: Duration,
    refreshed_token: &str,
    service_type: ServiceType,
) -> Arc<AuthService> {
    auth_service_with_provider(
        Arc::new(RefreshingTokenProvider::new(
            initial_token,
            initial_ttl,
            refreshed_token,
        )),
        service_type,
    )
}
