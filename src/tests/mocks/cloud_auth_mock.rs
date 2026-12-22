//! Authentication stubs for the cloud FS tests.
//!
//! The cloud FS tests only receive real HTTP through mockito; authentication itself is not
//! what they verify. Constructing a `FileSystem` still needs an `AuthService`, so each FS's
//! tests used to write their own "`AuthTokenProvider` that returns a fixed token" and
//! "`TokenStorage` that does nothing" (consolidated into this module in #711).
//!
//! [`RefreshingTokenProvider`] is also provided for tests that want to verify the token refresh
//! itself. "Automatic refresh before sending" and "explicit refresh after receiving a 401" are
//! told apart by the expiry of the initial token, so the caller specifies the expiry (see
//! [`auth_service_refreshing`]).

use crate::application::auth_service::AuthService;
use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage};
use crate::domain::error::AppError;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

/// An `AuthTokenProvider` that always returns the same access token on sign-in.
///
/// The expiry is one hour away, so [`AuthToken::needs_refresh`] is `false` and `refresh` is
/// never called (if it is called, that is an unintended route, so it returns an error).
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

    fn refresh(
        &self,
        _config: &AuthConfig,
        _refresh_token: &str,
    ) -> Result<AuthToken, crate::domain::auth::RefreshError> {
        Err(crate::domain::auth::RefreshError::Rejected(
            AppError::AuthenticationError(
                "StaticTokenProvider does not refresh".to_string().into(),
            ),
        ))
    }
}

/// A `TokenStorage` that does not persist. Reads always answer "nothing saved".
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

/// An `AuthTokenProvider` that returns `initial_token` on sign-in and `refreshed_token` on
/// refresh.
///
/// `initial_ttl` is the expiry of the initial token. If it is shorter than the
/// [`AuthToken::needs_refresh`] threshold (10 minutes), the automatic refresh before sending
/// runs; if it is longer, only the "explicit refresh after receiving a 401" runs. Which one is
/// verified depends on the caller's `initial_ttl`.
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
            // A refresh_token is needed to enter the refresh route.
            refresh_token: Some("refresh_token_value".to_string()),
            expires_at: Some(SystemTime::now() + self.initial_ttl),
            user_email: None,
            organization_name: None,
            user_display_name: None,
        })
    }

    fn refresh(
        &self,
        _config: &AuthConfig,
        _refresh_token: &str,
    ) -> Result<AuthToken, crate::domain::auth::RefreshError> {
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

/// A test `AuthConfig`.
///
/// The point is to vary `client_secret` according to the [`AuthConfig::is_ready`] contract:
/// the BYO schemes (Google Drive / Box) fail `start_login` with `CredentialsNotConfigured`
/// unless it is `Some`, while Dropbox is a public client with PKCE, so it is `None` in real
/// use too (#613). `tenant_id` / `scopes` are not read by the stub provider, so fixed values
/// will do.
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

/// Creates an `AuthService` that is already signed in with any stub provider.
///
/// For one-off scenarios that [`StaticTokenProvider`] / [`RefreshingTokenProvider`] do not
/// cover (having no refresh token, for example), the test writes its own provider and passes
/// it to this.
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
        .expect("signing in with the stub provider always succeeds");
    auth_service
}

/// An `AuthService` that is signed in and always returns `token`.
pub fn auth_service_with_token(token: &str, service_type: ServiceType) -> Arc<AuthService> {
    auth_service_with_provider(Arc::new(StaticTokenProvider::new(token)), service_type)
}

/// An `AuthService` that is **not signed in** (holds no token).
///
/// For tests that verify the error route when unauthenticated.
pub fn auth_service_logged_out(service_type: ServiceType) -> Arc<AuthService> {
    Arc::new(AuthService::new(
        Arc::new(StaticTokenProvider::new("unused")),
        Arc::new(NoopTokenStorage),
        test_auth_config(service_type),
    ))
}

/// An `AuthService` that is signed in and switches to `refreshed_token` once refreshed.
///
/// For the meaning of `initial_ttl`, see [`RefreshingTokenProvider`].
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

/// A signed-in `AuthService` whose access token is due for a refresh, and the count of the
/// refreshes. For tests that a route asks for no token.
pub fn auth_service_counting_refreshes(
    service_type: ServiceType,
) -> (Arc<AuthService>, Arc<AtomicUsize>) {
    struct Counting(RefreshingTokenProvider, Arc<AtomicUsize>);
    impl AuthTokenProvider for Counting {
        fn login(
            &self,
            config: &AuthConfig,
            parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            self.0.login(config, parent_window)
        }
        fn refresh(
            &self,
            config: &AuthConfig,
            refresh_token: &str,
        ) -> Result<AuthToken, crate::domain::auth::RefreshError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.refresh(config, refresh_token)
        }
    }

    let refreshes = Arc::new(AtomicUsize::new(0));
    let provider =
        RefreshingTokenProvider::new("initial_token", Duration::from_secs(300), "refreshed_token");
    let auth = auth_service_with_provider(
        Arc::new(Counting(provider, refreshes.clone())),
        service_type,
    );
    (auth, refreshes)
}
