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
