use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// デフォルト Client ID（Nextfiler 公式）
pub const DEFAULT_CLIENT_ID: &str = "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx";
pub const DEFAULT_TENANT_ID: &str = "common";
pub const DEFAULT_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access", // リフレッシュトークン取得に必要
];

/// 認証設定（方式非依存）
#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub client_id: String,
    pub tenant_id: String,
    pub scopes: Vec<String>,
}

impl AuthConfig {
    /// AppConfig から AuthConfig を生成
    pub fn from_sharepoint_config(sp: &Option<super::config::SharePointConfig>) -> Self {
        match sp {
            Some(c) => Self {
                client_id: c
                    .client_id
                    .clone()
                    .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string()),
                tenant_id: c
                    .tenant_id
                    .clone()
                    .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
                scopes: DEFAULT_SCOPES.iter().map(|s| s.to_string()).collect(),
            },
            None => Self::default(),
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            client_id: DEFAULT_CLIENT_ID.to_string(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            scopes: DEFAULT_SCOPES.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// アクセストークン（方式非依存）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    #[serde(with = "system_time_serde")]
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
}

impl AuthToken {
    pub fn is_expired(&self) -> bool {
        match self.expires_at {
            Some(exp) => SystemTime::now() >= exp,
            None => true,
        }
    }

    /// 有効期限の10分前なら true（リフレッシュ推奨）
    pub fn needs_refresh(&self) -> bool {
        match self.expires_at {
            Some(exp) => {
                let margin = Duration::from_secs(600); // 10分マージン（SPトークン有効期限60分向け）
                SystemTime::now() + margin >= exp
            }
            None => true,
        }
    }
}

/// トークンプロバイダー trait（方式非依存）
pub trait AuthTokenProvider: Send + Sync {
    /// 対話的ログイン（ブラウザ起動等）
    fn login(
        &self,
        config: &AuthConfig,
        parent_window: Option<isize>,
    ) -> Result<AuthToken, AppError>;
    /// リフレッシュトークンによる更新
    fn refresh(&self, config: &AuthConfig, refresh_token: &str) -> Result<AuthToken, AppError>;
}

/// トークン永続化 trait（方式非依存）
pub trait TokenStorage: Send + Sync {
    fn save(&self, token: &AuthToken) -> Result<(), AppError>;
    fn load(&self) -> Result<Option<AuthToken>, AppError>;
    fn clear(&self) -> Result<(), AppError>;
}

mod system_time_serde {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S>(time: &Option<SystemTime>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match time {
            Some(t) => {
                let duration = t.duration_since(UNIX_EPOCH).unwrap_or_default();
                serializer.serialize_some(&duration.as_secs())
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<SystemTime>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt: Option<u64> = Option::deserialize(deserializer)?;
        Ok(opt.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)))
    }
}
