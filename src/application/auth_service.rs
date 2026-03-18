use crate::domain::auth::{AuthConfig, AuthToken, AuthTokenProvider, TokenStorage};
use crate::domain::error::AppError;
use std::sync::{Arc, Mutex};

pub struct AuthService {
    provider: Arc<dyn AuthTokenProvider>,
    storage: Arc<dyn TokenStorage>,
    config: AuthConfig,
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
            config,
            current_token: Mutex::new(None),
        }
    }

    /// 対話的ログイン
    pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
        let token = self.provider.login(&self.config, parent)?;
        self.storage.save(&token)?;
        let cloned = token.clone();
        *self.current_token.lock().unwrap() = Some(token);
        Ok(cloned)
    }

    /// ログアウト
    pub fn logout(&self) -> Result<(), AppError> {
        *self.current_token.lock().unwrap() = None;
        self.storage.clear()
    }

    pub fn is_authenticated(&self) -> bool {
        self.current_token
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|t| !t.is_expired())
    }

    /// 有効なアクセストークンを取得（必要に応じて自動リフレッシュ）
    pub fn get_access_token(&self) -> Result<String, AppError> {
        let mut guard = self.current_token.lock().unwrap();
        if let Some(ref token) = *guard {
            if !token.needs_refresh() {
                return Ok(token.access_token.clone());
            }
            // リフレッシュ試行
            if let Some(ref rt) = token.refresh_token {
                match self.provider.refresh(&self.config, rt) {
                    Ok(new_token) => {
                        let _ = self.storage.save(&new_token);
                        let at = new_token.access_token.clone();
                        *guard = Some(new_token);
                        return Ok(at);
                    }
                    Err(_) => {
                        *guard = None;
                        return Err(AppError::AuthenticationError(
                            "トークンのリフレッシュに失敗しました。再ログインしてください。"
                                .to_string(),
                        ));
                    }
                }
            }
        }
        Err(AppError::AuthenticationError("未認証です".to_string()))
    }

    /// バックグラウンドでのトークンリフレッシュを試みる
    /// リフレッシュが実行され成功した場合は Ok(true), 不要だった場合は Ok(false) を返す。
    pub fn try_background_refresh(&self) -> Result<bool, AppError> {
        // 現在のトークンの状態確認フェーズ (ロック最小化)
        let rt = {
            let guard = self.current_token.lock().unwrap();
            match &*guard {
                Some(token) => {
                    if !token.needs_refresh() {
                        return Ok(false); // リフレッシュ不要
                    }
                    token.refresh_token.clone()
                }
                None => return Err(AppError::AuthenticationError("未認証です".to_string())),
            }
        };

        // リフレッシュ実行フェーズ (ロック非保持)
        if let Some(refresh_token) = rt {
            match self.provider.refresh(&self.config, &refresh_token) {
                Ok(new_token) => {
                    let _ = self.storage.save(&new_token);
                    // 新しいトークンの書き込み
                    let mut guard = self.current_token.lock().unwrap();
                    *guard = Some(new_token);
                    Ok(true)
                }
                Err(e) => {
                    let mut guard = self.current_token.lock().unwrap();
                    *guard = None; // 失敗時はセッション破棄
                    Err(AppError::AuthenticationError(format!(
                        "バックグラウンドリフレッシュ失敗: {}",
                        e
                    )))
                }
            }
        } else {
            Err(AppError::AuthenticationError(
                "リフレッシュトークンがありません".to_string(),
            ))
        }
    }

    /// 起動時のセッション復元
    pub fn try_restore_session(&self) -> Result<bool, AppError> {
        if let Some(token) = self.storage.load()? {
            if !token.is_expired() {
                *self.current_token.lock().unwrap() = Some(token);
                return Ok(true);
            }
            // 期限切れの場合はリフレッシュを試みる
            if let Some(ref rt) = token.refresh_token {
                match self.provider.refresh(&self.config, rt) {
                    Ok(new_token) => {
                        let _ = self.storage.save(&new_token);
                        *self.current_token.lock().unwrap() = Some(new_token);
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

    pub fn get_user_display(&self) -> Option<String> {
        self.current_token
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|t| t.user_display_name.clone().or_else(|| t.user_email.clone()))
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
            *self.stored.lock().unwrap() = Some(token.clone());
            Ok(())
        }

        fn load(&self) -> Result<Option<AuthToken>, AppError> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn clear(&self) -> Result<(), AppError> {
            *self.stored.lock().unwrap() = None;
            Ok(())
        }
    }

    fn make_service(access_token: &str, service_type: ServiceType) -> AuthService {
        let config = AuthConfig {
            client_id: "test-client".to_string(),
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
        assert!(!svc.is_authenticated());
    }

    #[test]
    fn test_start_login_authenticates() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        let token = svc.start_login(None).unwrap();
        assert_eq!(token.access_token, "token-sp");
        assert!(svc.is_authenticated());
    }

    #[test]
    fn test_logout_clears_authentication() {
        let svc = make_service("token-sp", ServiceType::SharePoint);
        svc.start_login(None).unwrap();
        assert!(svc.is_authenticated());
        svc.logout().unwrap();
        assert!(!svc.is_authenticated());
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

        assert!(sp_svc.is_authenticated(), "SharePoint は認証済みであるべき");
        assert!(
            !od_svc.is_authenticated(),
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
            !sp_svc.is_authenticated(),
            "SharePoint はログアウト済みであるべき"
        );
        assert!(
            od_svc.is_authenticated(),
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
        assert!(sp_svc.is_authenticated());
        assert!(!odb_svc.is_authenticated());
        assert!(odp_svc.is_authenticated());
    }

    #[test]
    fn test_storage_of_two_instances_is_separate() {
        let sp_storage = Arc::new(MockStorage::default());
        let od_storage = Arc::new(MockStorage::default());

        let sp_config = AuthConfig {
            client_id: "c".to_string(),
            tenant_id: "t".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        let od_config = AuthConfig {
            client_id: "c".to_string(),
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
