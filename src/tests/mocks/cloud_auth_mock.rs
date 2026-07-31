//! クラウド FS テスト用の認証スタブ。
//!
//! クラウド FS のテストは実 HTTP を mockito で受けるだけで、認証そのものは検証対象では
//! ない。それでも `FileSystem` の構築には `AuthService` が要るため、各 FS のテストが
//! 「固定トークンを返す `AuthTokenProvider`」と「何もしない `TokenStorage`」を
//! 個別に書いている。ここへ集約して重複を断つ（共通化そのものは #711 の範囲。
//! 本モジュールは #891 で追加した新規テストの受け皿として先に用意したもので、
//! 既存テストの移行は #711 で行う）。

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
            "StaticTokenProvider does not refresh".to_string(),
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

/// ログイン済みで、常に `token` を返す `AuthService`。
///
/// `client_secret` を埋めてあるのは、BYO 方式（Google Drive / Box）の
/// [`AuthConfig::is_ready`] を満たして `start_login` を通すため。
pub fn auth_service_with_token(token: &str, service_type: ServiceType) -> Arc<AuthService> {
    let auth_service = Arc::new(AuthService::new(
        Arc::new(StaticTokenProvider::new(token)),
        Arc::new(NoopTokenStorage),
        AuthConfig {
            client_id: "dummy".to_string(),
            client_secret: Some("dummy".to_string()),
            tenant_id: "dummy".to_string(),
            scopes: vec![],
            service_type,
        },
    ));
    auth_service
        .start_login(None)
        .expect("StaticTokenProvider でのログインは必ず成功する");
    auth_service
}
