use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
use crate::domain::error::{AppError, ErrorDetail};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

pub struct AuthService {
    provider: Arc<dyn AuthTokenProvider>,
    storage: Arc<dyn TokenStorage>,
    /// 認証設定。Bring-your-own credentials（Google Drive）の登録を再起動なしで反映するため、
    /// 内部可変にして実行中に差し替え可能とする。
    config: RwLock<AuthConfig>,
    current_token: Mutex<Option<AuthToken>>,
}

impl AuthService {
    pub fn new(
        provider: Arc<dyn AuthTokenProvider>,
        storage: Arc<dyn TokenStorage>,
        config: AuthConfig,
    ) -> Self {
        Self {
            provider,
            storage,
            config: RwLock::new(config),
            current_token: Mutex::new(None),
        }
    }

    fn lock_token(&self) -> Result<MutexGuard<'_, Option<AuthToken>>, AppError> {
        self.current_token
            .lock()
            .map_err(|_| AppError::InternalError("Mutex poisoned".into()))
    }

    /// 現在の認証設定のスナップショットを返す（プロバイダー呼び出し用）。
    fn config_snapshot(&self) -> AuthConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 認証設定を差し替える（資格情報の再登録を実行中に反映する）。
    pub fn update_config(&self, config: AuthConfig) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = config;
    }

    /// 現在の資格情報 `(client_id, client_secret)` を返す。
    ///
    /// 設定ダイアログでの credentials 変更を検知し、変更時に旧トークン/セッションを
    /// 破棄する判定に用いる（保存トークンは旧 OAuth client に紐づくため）。
    pub fn current_credentials(&self) -> (String, Option<String>) {
        let config = self.config.read().unwrap_or_else(|e| e.into_inner());
        (config.client_id.clone(), config.client_secret.clone())
    }

    /// 対話的ログインに必要な資格情報が揃っているか。
    pub fn credentials_ready(&self) -> bool {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_ready()
    }

    /// 対話的ログイン
    pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
        let config = self.config_snapshot();
        if !config.is_ready() {
            let service = match config.service_type {
                crate::domain::auth::ServiceType::GoogleDrive => "Google Drive",
                // 文言の振り分け（`AppError::message_key`）が brand_name と比べるので同じ値から作る。
                crate::domain::auth::ServiceType::Dropbox => {
                    crate::domain::auth::ServiceType::Dropbox.brand_name()
                }
                crate::domain::auth::ServiceType::Box => "Box",
                crate::domain::auth::ServiceType::PCloud => "pCloud",
                crate::domain::auth::ServiceType::OneDriveBusiness
                | crate::domain::auth::ServiceType::OneDrivePersonal => "OneDrive",
                crate::domain::auth::ServiceType::SharePoint => "SharePoint",
            };
            return Err(AppError::CredentialsNotConfigured(service.to_string()));
        }
        let token = self.provider.login(&config, parent)?;
        self.storage.save(&token)?;
        let cloned = token.clone();
        *self.lock_token()? = Some(token);
        Ok(cloned)
    }

    /// ログアウト
    pub fn logout(&self) -> Result<(), AppError> {
        *self.lock_token()? = None;
        self.storage.clear()
    }

    pub fn is_authenticated(&self) -> Result<bool, AppError> {
        let guard = self.lock_token()?;
        Ok(guard.as_ref().is_some_and(|t| !t.is_expired()))
    }

    /// 有効なアクセストークンを取得（必要に応じて自動リフレッシュ）
    pub fn get_access_token(&self) -> Result<String, AppError> {
        let mut guard = self.lock_token()?;
        if let Some(ref token) = *guard {
            if !token.needs_refresh() {
                return Ok(token.access_token.clone());
            }
            // リフレッシュ試行
            if let Some(ref rt) = token.refresh_token {
                match self.provider.refresh(&self.config_snapshot(), rt) {
                    Ok(new_token) => {
                        let _ = self.storage.save(&new_token);
                        let at = new_token.access_token.clone();
                        *guard = Some(new_token);
                        return Ok(at);
                    }
                    Err(_) => {
                        *guard = None;
                        return Err(AppError::AuthenticationError(ErrorDetail::key(
                            "error-detail-token-refresh-failed",
                        )));
                    }
                }
            }
        }
        Err(AppError::AuthenticationError(ErrorDetail::key(
            "error-detail-not-signed-in",
        )))
    }

    /// サーバー側の 401 応答など、トークンが無効になった際に強制リフレッシュする。
    /// `needs_refresh()` の結果に関わらず即座にリフレッシュを試みる。
    pub fn force_refresh(&self) -> Result<String, AppError> {
        let rt = {
            let guard = self.lock_token()?;
            match &*guard {
                Some(token) => token.refresh_token.clone(),
                None => {
                    return Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-not-signed-in",
                    )));
                }
            }
        };
        if let Some(refresh_token) = rt {
            match self
                .provider
                .refresh(&self.config_snapshot(), &refresh_token)
            {
                Ok(new_token) => {
                    let _ = self.storage.save(&new_token);
                    let at = new_token.access_token.clone();
                    *self.lock_token()? = Some(new_token);
                    Ok(at)
                }
                Err(_) => {
                    *self.lock_token()? = None;
                    Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-token-refresh-failed",
                    )))
                }
            }
        } else {
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-no-refresh-token",
            )))
        }
    }

    /// バックグラウンドでのトークンリフレッシュを試みる
    /// リフレッシュが実行され成功した場合は Ok(true), 不要だった場合は Ok(false) を返す。
    pub fn try_background_refresh(&self) -> Result<bool, AppError> {
        // 現在のトークンの状態確認フェーズ (ロック最小化)
        let rt = {
            let guard = self.lock_token()?;
            match &*guard {
                Some(token) => {
                    if !token.needs_refresh() {
                        return Ok(false); // リフレッシュ不要
                    }
                    token.refresh_token.clone()
                }
                None => {
                    return Err(AppError::AuthenticationError(ErrorDetail::key(
                        "error-detail-not-signed-in",
                    )));
                }
            }
        };

        // リフレッシュ実行フェーズ (ロック非保持)
        if let Some(refresh_token) = rt {
            match self
                .provider
                .refresh(&self.config_snapshot(), &refresh_token)
            {
                Ok(new_token) => {
                    let _ = self.storage.save(&new_token);
                    // 新しいトークンの書き込み
                    *self.lock_token()? = Some(new_token);
                    Ok(true)
                }
                Err(e) => {
                    *self.lock_token()? = None; // 失敗時はセッション破棄
                    Err(AppError::AuthenticationError(ErrorDetail::key_with(
                        "error-detail-background-refresh-failed",
                        vec![("message", e.to_string())],
                    )))
                }
            }
        } else {
            Err(AppError::AuthenticationError(ErrorDetail::key(
                "error-detail-no-refresh-token",
            )))
        }
    }

    /// 起動時のセッション復元
    pub fn try_restore_session(&self) -> Result<bool, AppError> {
        if let Some(token) = self.storage.load()? {
            if !token.is_expired() {
                *self.lock_token()? = Some(token);
                return Ok(true);
            }
            // 期限切れの場合はリフレッシュを試みる
            if let Some(ref rt) = token.refresh_token {
                match self.provider.refresh(&self.config_snapshot(), rt) {
                    Ok(new_token) => {
                        let _ = self.storage.save(&new_token);
                        *self.lock_token()? = Some(new_token);
                        return Ok(true);
                    }
                    Err(e) => {
                        log::warn!(
                            "セッション復元: リフレッシュ失敗 ({}). ストレージをクリアします。",
                            e
                        );
                        let _ = self.storage.clear();
                    }
                }
            } else {
                // refresh_token がない場合（offline_access スコープ不足など）は再ログイン必須
                log::warn!(
                    "セッション復元: refresh_token がありません。ストレージをクリアします。"
                );
                let _ = self.storage.clear();
            }
        }
        Ok(false)
    }

    pub fn get_user_display(&self) -> Result<Option<String>, AppError> {
        let guard = self.lock_token()?;
        Ok(guard
            .as_ref()
            .and_then(|t| t.user_display_name.clone().or_else(|| t.user_email.clone())))
    }

    /// Business ノード表示用の組織名を返す。
    /// 優先順位: companyName → userPrincipalName のドメイン部分 → "Business"
    pub fn get_organization_display(&self) -> Result<String, AppError> {
        let guard = self.lock_token()?;
        if let Some(token) = guard.as_ref() {
            if let Some(name) = &token.organization_name {
                return Ok(name.clone());
            }
            if let Some(email) = &token.user_email
                && let Some((_, domain)) = email.split_once('@')
                && !domain.is_empty()
            {
                let label = domain
                    .strip_suffix(".onmicrosoft.com")
                    .unwrap_or(domain)
                    .to_string();
                return Ok(label);
            }
        }
        Ok("Business".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::auth::{
        AuthConfig, AuthToken, AuthTokenProvider, ServiceType, TokenStorage,
    };
    use crate::domain::error::AppError;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    // ──────────────────────────────────────────────────
    // テスト用モック
    // ──────────────────────────────────────────────────

    /// ログインすると常に固定トークンを返すモックプロバイダー
    struct MockProvider {
        token: AuthToken,
    }

    impl MockProvider {
        fn new(access_token: &str) -> Self {
            Self {
                token: AuthToken {
                    access_token: access_token.to_string(),
                    refresh_token: Some("refresh".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
            }
        }
    }

    impl AuthTokenProvider for MockProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, AppError> {
            Ok(self.token.clone())
        }
    }

    /// インメモリのモックストレージ（ファイルを使わない）
    #[derive(Default)]
    struct MockStorage {
        stored: Mutex<Option<AuthToken>>,
    }

    impl TokenStorage for MockStorage {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            *self.stored.lock().expect("MockStorage lock poisoned") = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self
                .stored
                .lock()
                .expect("MockStorage lock poisoned")
                .clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().expect("MockStorage lock poisoned") = None;
            Ok(())
        }
    }

    fn make_service(access_token: &str, service_type: ServiceType) -> AuthService {
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: "test-tenant".to_string(),
            scopes: vec![],
            service_type,
        };
        AuthService::new(
            Arc::new(MockProvider::new(access_token)),
            Arc::new(MockStorage::default()),
            config,
        )
    }

    // ──────────────────────────────────────────────────
    // 単体テスト
    // ──────────────────────────────────────────────────

    #[test]
    fn test_initial_state_is_unauthenticated() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        assert!(!svc.is_authenticated().unwrap());
    }

    #[test]
    fn test_start_login_authenticates() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        let token = svc.start_login(None).unwrap();
        assert_eq!(token.access_token, "token-sp");
        assert!(svc.is_authenticated().unwrap());
    }

    /// app key を書いていない Dropbox は、provider へ渡す前に `CredentialsNotConfigured` で
    /// 止まり、Dropbox 専用の文言へ振り分けられる（#2821）。ツリー・Omnibar の入口はここで止まる
    /// （メニューは `handle_dropbox_login` の事前の門番で先に戻る。GD / Box と同じ形）。
    #[test]
    fn test_start_login_unconfigured_dropbox_returns_credentials_not_configured() {
        let svc = AuthService::new(
            Arc::new(MockProvider::new("token-db")),
            Arc::new(MockStorage::default()),
            AuthConfig::from_dropbox_config(&None),
        );
        assert!(!svc.credentials_ready());
        match svc.start_login(None) {
            Err(err @ AppError::CredentialsNotConfigured(_)) => assert_eq!(
                err.message_key(),
                "error-credentials-not-configured-dropbox",
                "作る側の service 名が振り分けの基準とずれると共通の文言（client_secret を案内）へ落ちる"
            ),
            other => panic!("未構成の Dropbox は CredentialsNotConfigured のはず: {other:?}"),
        }
        assert!(!svc.is_authenticated().unwrap());
    }

    #[test]
    fn test_logout_clears_authentication() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        svc.start_login(None).unwrap();
        assert!(svc.is_authenticated().unwrap());
        svc.logout().unwrap();
        assert!(!svc.is_authenticated().unwrap());
    }

    /// **ログアウト後は、既に作られたクラウド FS からもサービスへ届かない**（#1593）。
    ///
    /// クラウド FS には [`FileSystem::retire`](crate::domain::FileSystem::retire) を実装して
    /// いない。実装しない根拠がこれで、資格情報を持つのは FS ではなく共有の `AuthService` の
    /// 側だから——`logout()` がトークンを消せば、旧 `Arc` を掴んだままのタブや実行中ジョブも
    /// **トークンを取り出す時点で**止まる。接続型 FS（資格情報がクライアント／プールの中に
    /// ある）と扱いが違うのはこの一点なので、根拠のほうをテストで固定しておく。
    ///
    /// ここで見るのは `is_authenticated()` ではなくトークンの取り出し。認証状態の表示と、
    /// 実際に要求へ載せる値の取得は別の関数で、後者が通ってしまうと通信できてしまう。
    #[test]
    fn cloud_logged_out_filesystem_cannot_reach_the_service() {
        let auth = Arc::new(make_service("token-sp", ServiceType::SharePoint));
        auth.start_login(None).unwrap();
        // FS が握るのはこの `Arc`。ログアウト後もこのハンドル自体は生き続ける。
        let held_by_a_tab = auth.clone();
        assert!(held_by_a_tab.get_access_token().is_ok());

        auth.logout().unwrap();

        assert!(
            matches!(
                held_by_a_tab.get_access_token(),
                Err(AppError::AuthenticationError(_))
            ),
            "ログアウト後は旧ハンドルからトークンを取り出せてはいけない"
        );
    }

    // ──────────────────────────────────────────────────
    // 複数インスタンス共存テスト（Issue #50）
    // ──────────────────────────────────────────────────

    #[test]
    fn test_two_instances_are_independent_after_login() {
        let sp_svc = make_service("token-sharepoint", ServiceType::SharePoint);
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        // SharePoint のみログイン
        sp_svc.start_login(None).unwrap();

        assert!(
            sp_svc.is_authenticated().unwrap(),
            "SharePoint は認証済みであるべき"
        );
        assert!(
            !od_svc.is_authenticated().unwrap(),
            "OneDrive は未認証のままであるべき"
        );
    }

    #[test]
    fn test_logout_of_one_does_not_affect_other() {
        let sp_svc = make_service("token-sharepoint", ServiceType::SharePoint);
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        sp_svc.start_login(None).unwrap();
        od_svc.start_login(None).unwrap();

        // SharePoint のみログアウト
        sp_svc.logout().unwrap();

        assert!(
            !sp_svc.is_authenticated().unwrap(),
            "SharePoint はログアウト済みであるべき"
        );
        assert!(
            od_svc.is_authenticated().unwrap(),
            "OneDrive は認証済みのままであるべき"
        );
    }

    #[test]
    fn test_each_instance_returns_own_access_token() {
        let sp_svc = make_service("token-sharepoint", ServiceType::SharePoint);
        let od_svc = make_service("token-onedrive", ServiceType::OneDriveBusiness);

        sp_svc.start_login(None).unwrap();
        od_svc.start_login(None).unwrap();

        let sp_token = sp_svc.get_access_token().unwrap();
        let od_token = od_svc.get_access_token().unwrap();

        assert_eq!(sp_token, "token-sharepoint");
        assert_eq!(od_token, "token-onedrive");
        assert_ne!(
            sp_token, od_token,
            "各インスタンスのトークンは独立しているべき"
        );
    }

    #[test]
    fn test_three_instances_sharepoint_onedrive_business_personal_are_independent() {
        let sp_svc = make_service("token-sp", ServiceType::SharePoint);
        let odb_svc = make_service("token-odb", ServiceType::OneDriveBusiness);
        let odp_svc = make_service("token-odp", ServiceType::OneDrivePersonal);

        sp_svc.start_login(None).unwrap();
        odb_svc.start_login(None).unwrap();
        odp_svc.start_login(None).unwrap();

        assert_eq!(sp_svc.get_access_token().unwrap(), "token-sp");
        assert_eq!(odb_svc.get_access_token().unwrap(), "token-odb");
        assert_eq!(odp_svc.get_access_token().unwrap(), "token-odp");

        // OneDrive Business をログアウトしても他には影響しない
        odb_svc.logout().unwrap();
        assert!(sp_svc.is_authenticated().unwrap());
        assert!(!odb_svc.is_authenticated().unwrap());
        assert!(odp_svc.is_authenticated().unwrap());
    }

    // ──────────────────────────────────────────────────
    // OneDrive Business / Personal 独立性テスト（Issue #73）
    // ──────────────────────────────────────────────────

    #[test]
    fn test_onedrive_business_token_independent() {
        // Business にログインしても Personal には影響しない
        let business_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let personal_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        business_svc.start_login(None).unwrap();

        assert!(
            business_svc.is_authenticated().unwrap(),
            "Business は認証済みであるべき"
        );
        assert!(
            !personal_svc.is_authenticated().unwrap(),
            "Personal は未認証のままであるべき"
        );
        assert_eq!(business_svc.get_access_token().unwrap(), "odb-token");
        assert!(
            personal_svc.get_access_token().is_err(),
            "Personal は未認証のためエラーが返るべき"
        );
    }

    #[test]
    fn test_onedrive_personal_token_independent() {
        // Personal にログインしても Business には影響しない
        let business_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let personal_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        personal_svc.start_login(None).unwrap();

        assert!(
            !business_svc.is_authenticated().unwrap(),
            "Business は未認証のままであるべき"
        );
        assert!(
            personal_svc.is_authenticated().unwrap(),
            "Personal は認証済みであるべき"
        );
        assert_eq!(personal_svc.get_access_token().unwrap(), "odp-token");
        assert!(
            business_svc.get_access_token().is_err(),
            "Business は未認証のためエラーが返るべき"
        );
    }

    #[test]
    fn test_sharepoint_token_not_interfere_onedrive() {
        // SharePoint にログインしても OneDrive 系には影響しない
        let sp_svc = make_service("sp-token", ServiceType::SharePoint);
        let odb_svc = make_service("odb-token", ServiceType::OneDriveBusiness);
        let odp_svc = make_service("odp-token", ServiceType::OneDrivePersonal);

        sp_svc.start_login(None).unwrap();

        assert!(
            sp_svc.is_authenticated().unwrap(),
            "SharePoint は認証済みであるべき"
        );
        assert!(
            !odb_svc.is_authenticated().unwrap(),
            "OneDrive Business は未認証のままであるべき"
        );
        assert!(
            !odp_svc.is_authenticated().unwrap(),
            "OneDrive Personal は未認証のままであるべき"
        );
    }

    // ──────────────────────────────────────────────────
    // トークンリフレッシュテスト（Issue #73）
    // ──────────────────────────────────────────────────

    /// ログイン時にリフレッシュが必要な（有効期限が近い）トークンを返し、
    /// リフレッシュ時には新しいトークンを返すプロバイダー
    struct MockRefreshProvider {
        login_token: AuthToken,
        refreshed_token: AuthToken,
    }

    impl MockRefreshProvider {
        /// near_expiry: true の場合は有効期限を 5分後に設定（リフレッシュマージン 10分 > 5分）
        fn new(login_at: &str, refresh_at: &str, near_expiry: bool) -> Self {
            let login_expiry = if near_expiry {
                Some(SystemTime::now() + Duration::from_secs(300)) // 5分後（マージン内）
            } else {
                Some(SystemTime::now() + Duration::from_secs(3600)) // 1時間後
            };
            Self {
                login_token: AuthToken {
                    access_token: login_at.to_string(),
                    refresh_token: Some("rt-value".to_string()),
                    expires_at: login_expiry,
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refreshed_token: AuthToken {
                    access_token: refresh_at.to_string(),
                    refresh_token: Some("rt-value-new".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
            }
        }
    }

    impl AuthTokenProvider for MockRefreshProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.login_token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, AppError> {
            Ok(self.refreshed_token.clone())
        }
    }

    fn make_service_with_refresh(
        login_token: &str,
        refresh_token: &str,
        service_type: ServiceType,
    ) -> AuthService {
        let config = AuthConfig {
            client_id: "test-client".to_string(),
            client_secret: None,
            tenant_id: "test-tenant".to_string(),
            scopes: vec![],
            service_type,
        };
        AuthService::new(
            Arc::new(MockRefreshProvider::new(login_token, refresh_token, true)),
            Arc::new(MockStorage::default()),
            config,
        )
    }

    #[test]
    fn test_token_refresh_business() {
        // Business トークンが有効期限間近の場合、get_access_token() がリフレッシュを行う
        let svc = make_service_with_refresh(
            "initial-odb",
            "refreshed-odb",
            ServiceType::OneDriveBusiness,
        );
        svc.start_login(None).unwrap();

        // ログイン後のトークンはリフレッシュマージン内（5分後に期限切れ）
        // get_access_token() はリフレッシュを試みて新しいトークンを返す
        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-odb",
            "Business トークンのリフレッシュ後に新しいトークンが返されるべき"
        );
    }

    #[test]
    fn test_token_refresh_personal() {
        // Personal トークンが有効期限間近の場合、get_access_token() がリフレッシュを行う
        let svc = make_service_with_refresh(
            "initial-odp",
            "refreshed-odp",
            ServiceType::OneDrivePersonal,
        );
        svc.start_login(None).unwrap();

        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-odp",
            "Personal トークンのリフレッシュ後に新しいトークンが返されるべき"
        );
    }

    #[test]
    fn test_is_authenticated_after_refresh() {
        // try_background_refresh() 後に is_authenticated() が true を返す
        let svc = make_service_with_refresh("initial", "refreshed", ServiceType::OneDriveBusiness);
        svc.start_login(None).unwrap();

        // リフレッシュ前も認証済み（ただしトークンはリフレッシュマージン内）
        assert!(
            svc.is_authenticated().unwrap(),
            "ログイン後は認証済みであるべき"
        );

        // バックグラウンドリフレッシュを実行
        let refreshed = svc.try_background_refresh().unwrap();
        assert!(refreshed, "リフレッシュが実行されるべき");

        // リフレッシュ後も認証済みのまま
        assert!(
            svc.is_authenticated().unwrap(),
            "リフレッシュ後も is_authenticated() が true を返すべき"
        );
        assert_eq!(
            svc.get_access_token().unwrap(),
            "refreshed",
            "リフレッシュ後は新しいトークンが返されるべき"
        );
    }

    // ──────────────────────────────────────────────────
    // get_access_token() / try_background_refresh() 詳細テスト（Issue #283）
    // ──────────────────────────────────────────────────

    /// refresh() 呼び出し回数を追跡するプロバイダー
    struct MockCountingProvider {
        login_token: AuthToken,
        refreshed_token: AuthToken,
        refresh_count: Arc<Mutex<usize>>,
        refresh_delay_ms: u64,
    }

    impl MockCountingProvider {
        fn new_with_count(
            login_at: &str,
            refresh_at: &str,
            login_expires_in_secs: u64,
            refresh_delay_ms: u64,
        ) -> (Self, Arc<Mutex<usize>>) {
            let count = Arc::new(Mutex::new(0usize));
            let provider = Self {
                login_token: AuthToken {
                    access_token: login_at.to_string(),
                    refresh_token: Some("rt".to_string()),
                    expires_at: Some(
                        SystemTime::now() + Duration::from_secs(login_expires_in_secs),
                    ),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refreshed_token: AuthToken {
                    access_token: refresh_at.to_string(),
                    refresh_token: Some("rt-new".to_string()),
                    expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
                    user_display_name: None,
                    user_email: None,
                    organization_name: None,
                },
                refresh_count: count.clone(),
                refresh_delay_ms,
            };
            (provider, count)
        }
    }

    impl AuthTokenProvider for MockCountingProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(self.login_token.clone())
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, AppError> {
            if self.refresh_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(self.refresh_delay_ms));
            }
            *self.refresh_count.lock().unwrap() += 1;
            Ok(self.refreshed_token.clone())
        }
    }

    /// refresh_token が None のトークンを返すプロバイダー（5分後期限切れ）
    struct MockNoRefreshTokenProvider;

    impl AuthTokenProvider for MockNoRefreshTokenProvider {
        fn login(
            &self,
            _config: &AuthConfig,
            _parent_window: Option<isize>,
        ) -> Result<AuthToken, AppError> {
            Ok(AuthToken {
                access_token: "token".to_string(),
                refresh_token: None,
                expires_at: Some(SystemTime::now() + Duration::from_secs(300)), // needs_refresh()=true
                user_display_name: None,
                user_email: None,
                organization_name: None,
            })
        }

        fn refresh(
            &self,
            _config: &AuthConfig,
            _refresh_token: &str,
        ) -> Result<AuthToken, AppError> {
            unreachable!("refresh_token は None のため呼ばれてはいけない")
        }
    }

    /// 最初の save() は成功し、2回目以降は失敗するストレージ
    struct MockStorageFailsAfterFirst {
        save_count: Mutex<usize>,
        stored: Mutex<Option<AuthToken>>,
    }

    impl MockStorageFailsAfterFirst {
        fn new() -> Self {
            Self {
                save_count: Mutex::new(0),
                stored: Mutex::new(None),
            }
        }
    }

    impl TokenStorage for MockStorageFailsAfterFirst {
        fn save(&self, token: &AuthToken) -> Result<(), AppError> {
            let mut count = self.save_count.lock().unwrap();
            *count += 1;
            if *count == 1 {
                *self.stored.lock().unwrap() = Some(token.clone());
                Ok(())
            } else {
                Err(AppError::InternalError("storage failure".into()))
            }
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            Ok(())
        }
    }

    fn make_counting_service(
        login_at: &str,
        refresh_at: &str,
        expires_in_secs: u64,
        delay_ms: u64,
    ) -> (AuthService, Arc<Mutex<usize>>) {
        let (provider, count) =
            MockCountingProvider::new_with_count(login_at, refresh_at, expires_in_secs, delay_ms);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(Arc::new(provider), Arc::new(MockStorage::default()), config);
        (svc, count)
    }

    #[test]
    fn test_get_access_token_valid_token_no_refresh_triggered() {
        // 1時間後に期限切れ → needs_refresh()=false → refresh() は呼ばれない
        let (svc, refresh_count) = make_counting_service("login-token", "refreshed-token", 3600, 0);
        svc.start_login(None).unwrap();

        let token = svc.get_access_token().unwrap();

        assert_eq!(token, "login-token");
        assert_eq!(
            *refresh_count.lock().unwrap(),
            0,
            "有効なトークンがある場合は refresh() が呼ばれてはいけない"
        );
    }

    #[test]
    fn test_get_access_token_no_refresh_token_returns_error() {
        // refresh_token=None + needs_refresh()=true → AuthenticationError
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(MockNoRefreshTokenProvider),
            Arc::new(MockStorage::default()),
            config,
        );
        svc.start_login(None).unwrap();

        let result = svc.get_access_token();

        assert!(
            matches!(result, Err(AppError::AuthenticationError(_))),
            "refresh_token が None の場合は AuthenticationError が返るべき"
        );
    }

    #[test]
    fn test_get_access_token_concurrent_calls_no_double_refresh() {
        // 5分後期限切れ（needs_refresh()=true）、refresh() に 50ms の遅延
        // get_access_token() は Mutex を保持したままリフレッシュするため
        // 後続スレッドはブロックされ、完了後は有効なトークンが返る → refresh() は 1 回のみ
        let (provider, refresh_count) =
            MockCountingProvider::new_with_count("login-token", "refreshed-token", 300, 50);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = Arc::new(AuthService::new(
            Arc::new(provider),
            Arc::new(MockStorage::default()),
            config,
        ));
        svc.start_login(None).unwrap();

        let handles: Vec<_> = (0..5)
            .map(|_| {
                let svc = Arc::clone(&svc);
                std::thread::spawn(move || svc.get_access_token())
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        for result in &results {
            assert_eq!(
                result.as_ref().unwrap(),
                "refreshed-token",
                "全スレッドが新しいトークンを受け取るべき"
            );
        }
        assert_eq!(
            *refresh_count.lock().unwrap(),
            1,
            "リフレッシュは 1 回だけ実行されるべき（二重リフレッシュなし）"
        );
    }

    #[test]
    fn test_get_access_token_storage_failure_still_updates_memory() {
        // ストレージへの保存が失敗しても、メモリ上のトークンは更新される
        // start_login() の 1 回目 save は成功し、get_access_token() 内の save は失敗する
        let (provider, _) =
            MockCountingProvider::new_with_count("login-token", "refreshed-token", 300, 0);
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(provider),
            Arc::new(MockStorageFailsAfterFirst::new()),
            config,
        );
        svc.start_login(None).unwrap();

        // storage.save() は失敗するが get_access_token() は新トークンを返す
        let token = svc.get_access_token().unwrap();
        assert_eq!(
            token, "refreshed-token",
            "ストレージ保存失敗でも新しいトークンが返るべき"
        );

        // メモリ上のトークンが更新されているため、次の呼び出しも新トークンを返す
        let token2 = svc.get_access_token().unwrap();
        assert_eq!(
            token2, "refreshed-token",
            "メモリ上のトークンが更新されているべき"
        );
    }

    #[test]
    fn test_try_background_refresh_no_refresh_token_returns_error() {
        // refresh_token=None + needs_refresh()=true → AuthenticationError
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let svc = AuthService::new(
            Arc::new(MockNoRefreshTokenProvider),
            Arc::new(MockStorage::default()),
            config,
        );
        svc.start_login(None).unwrap();

        let result = svc.try_background_refresh();

        assert!(
            matches!(result, Err(AppError::AuthenticationError(_))),
            "refresh_token が None の場合は AuthenticationError が返るべき"
        );
    }

    #[test]
    fn test_storage_of_two_instances_is_separate() {
        let sp_storage = Arc::new(MockStorage::default());
        let od_storage = Arc::new(MockStorage::default());

        let sp_config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let od_config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };

        let sp_svc = AuthService::new(
            Arc::new(MockProvider::new("sp-token")),
            sp_storage.clone(),
            sp_config,
        );
        let od_svc = AuthService::new(
            Arc::new(MockProvider::new("od-token")),
            od_storage.clone(),
            od_config,
        );

        sp_svc.start_login(None).unwrap();

        // SharePoint ストレージにのみ保存されている
        assert!(
            sp_storage.load().unwrap().is_some(),
            "SP ストレージに保存されているべき"
        );
        assert!(
            od_storage.load().unwrap().is_none(),
            "OD ストレージは空のままであるべき"
        );

        od_svc.start_login(None).unwrap();

        // 両方のストレージに独立して保存されている
        assert_eq!(sp_storage.load().unwrap().unwrap().access_token, "sp-token");
        assert_eq!(od_storage.load().unwrap().unwrap().access_token, "od-token");
    }
}
