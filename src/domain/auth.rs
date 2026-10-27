use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// デフォルト Client ID（NextFiler 公式）
///
/// パブリッククライアント（ネイティブ）＋PKCE 構成のため、`client_id` は公開識別子であり
/// ソースへ埋め込んでも秘匿性の問題はない（`client_secret` は使用しない）。
/// マルチテナント運用のため、対応する Azure アプリ登録は「任意の組織ディレクトリのアカウント」
/// として登録し、`tenant_id` は `DEFAULT_TENANT_ID` = `"common"` を既定とする。
pub const DEFAULT_CLIENT_ID: &str = "40d7f742-05cf-4c06-897a-c0f6009a1716";
pub const DEFAULT_TENANT_ID: &str = "common";

/// SharePoint 用スコープ
pub const SHAREPOINT_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// OneDrive for Business 用スコープ
pub const ONEDRIVE_BUSINESS_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Files.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// Microsoft Business (SharePoint + OneDrive for Business) 統合スコープ
/// 同一 Azure AD テナントで両サービスを単一ログインで利用するためのスコープ
pub const MICROSOFT_BUSINESS_SCOPES: &[&str] = &[
    "Files.ReadWrite",
    "Files.ReadWrite.All",
    "Sites.ReadWrite.All",
    "User.Read",
    "offline_access",
];

/// OneDrive Personal (MSA) 用スコープ
/// consumers エンドポイント経由で Graph API を使用するため Microsoft Graph スコープを指定する
pub const ONEDRIVE_PERSONAL_SCOPES: &[&str] = &["Files.ReadWrite", "User.Read", "offline_access"];

/// Google Drive 用スコープ
pub const GOOGLE_DRIVE_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
];

/// Dropbox 用スコープ
///
/// `sharing.read` は共有リンクの解決（#1806）に要る——`sharing/get_shared_link_metadata` は
/// このスコープでしか呼べず、`files.metadata.read` では 401 になる。**既存のトークンには
/// 付いていない**（Dropbox のリフレッシュトークンは発行時のスコープに縛られ、リフレッシュでは
/// 増えない）ので、更新後に共有リンクを開くと 1 度だけ `error-unauthorized`
/// （「もう一度ログインしてください」）が出て、再ログインで解消する。App Console 側でも
/// この権限を有効にしておくこと。
pub const DROPBOX_SCOPES: &[&str] = &[
    "files.content.read",
    "files.content.write",
    "files.metadata.read",
    "sharing.read",
];

/// Box 用スコープ
///
/// `root_readwrite` は認証ユーザーに対する読み書きアクセス（アップロード/ダウンロード/
/// フォルダー作成/削除など）。authorize リクエストで省略するとアプリ作成時の設定が
/// 使われるが、明示的に指定する。
pub const BOX_SCOPES: &[&str] = &["root_readwrite"];

/// pCloud の Client ID（NextFiler 公式アプリ、#2534）。
///
/// pCloud の OAuth は認可コードの交換（`oauth2_token`）に `client_secret` を要求し、PKCE も
/// 無い。secret は埋め込めないので、**トークン（implicit）フロー**を使う——こちらは
/// `client_id` だけで完結する（2026-10-20 実測）。`client_id` は公開識別子なので埋め込んでよい。
/// pCloud の My Apps で「Allow implicit grant」と Redirect URI `http://localhost:48486` を
/// 有効にしてある前提。
pub const PCLOUD_CLIENT_ID: &str = "YsSiHAq9JM4";

/// pCloud の API ホスト（米国・EU）。アカウントのデータ所在地ごとに固定で、**他方のホストへ
/// 投げたトークンは不正なトークンと同じ `result: 2094` で拒まれる**（2026-10-20 実測）。
/// 呼び出し側はこの順に試し、`2094` 以外が返ったほうを使う。
pub const PCLOUD_API_HOSTS: [&str; 2] = ["api.pcloud.com", "eapi.pcloud.com"];

/// pCloud のトークンを保存するときの有効期限。
///
/// トークンフローの応答には `expires_in` もリフレッシュトークンも無く、OAuth トークンでは
/// 期限を問い合わせる `listtokens` も `1000 Log in required` で拒まれる（実測）。文書にある
/// ログイントークンの既定（`authexpire` = 1 年）を仮置きする。これより前にサーバー側で
/// 失効した場合は API が `2094` を返し、FS は `Unauthorized` として再ログインを促す。
pub const PCLOUD_TOKEN_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// 後方互換エイリアス
pub const DEFAULT_SCOPES: &[&str] = MICROSOFT_BUSINESS_SCOPES;

/// 認証サービスの種別
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ServiceType {
    #[default]
    SharePoint,
    OneDriveBusiness,
    OneDrivePersonal,
    GoogleDrive,
    Dropbox,
    Box,
    PCloud,
}

impl ServiceType {
    /// ログ・認証起動用の安定したブランド識別子（`&'static str`）。
    ///
    /// i18n 表示ラベル（`tree-*`、統合スキームレジストリの `service_display_label`）が
    /// ロケール依存の `String` を返すのに対し、こちらはロケール非依存で `'static`。
    /// `AuthenticationOrchestrator::run_login` の `log_name`（`&'static str` 要求）や
    /// ログ出力に使う（#780、旧・呼び出し側の文字列リテラル直書きを集約）。
    pub fn brand_name(&self) -> &'static str {
        match self {
            ServiceType::SharePoint => "SharePoint",
            ServiceType::OneDriveBusiness => "OneDrive Business",
            ServiceType::OneDrivePersonal => "OneDrive Personal",
            ServiceType::GoogleDrive => "Google Drive",
            ServiceType::Dropbox => "Dropbox",
            ServiceType::Box => "Box",
            ServiceType::PCloud => "pCloud",
        }
    }
}

/// 認証設定（方式非依存）
#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub tenant_id: String,
    pub scopes: Vec<String>,
    pub service_type: ServiceType,
}

/// 空文字・空白のみの設定値を「未設定」(`None`) として扱うよう正規化する。
///
/// 過去のテナント GUID を消した跡などで `tenant_id = ""` が残ると `Some("")` となり、
/// `Option` ベースの fallback が効かずエンドポイントが壊れる。trim 後に空であれば
/// `None` に倒し、既定値（`tenant_id` なら `"common"`）へ確実にフォールバックさせる。
fn normalize_optional(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// `client_id` を解決する（未設定・空文字・空白は `DEFAULT_CLIENT_ID`）。
fn resolve_client_id(value: &Option<String>) -> String {
    normalize_optional(value).unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

/// `tenant_id` を解決する（未設定・空文字・空白は `DEFAULT_TENANT_ID` = `"common"`）。
///
/// これにより特定テナント GUID に依存せず、配布既定の `common` で動作する。
fn resolve_tenant_id(value: &Option<String>) -> String {
    normalize_optional(value).unwrap_or_else(|| DEFAULT_TENANT_ID.to_string())
}

impl AuthConfig {
    /// Microsoft Identity Platform エンドポイントに使用するテナントセグメントを返す
    /// OneDrivePersonal (MSA) の場合は "consumers"、それ以外は tenant_id
    pub fn tenant_segment(&self) -> &str {
        match self.service_type {
            ServiceType::OneDrivePersonal => "consumers",
            ServiceType::GoogleDrive
            | ServiceType::Dropbox
            | ServiceType::Box
            | ServiceType::PCloud => "",
            _ => &self.tenant_id,
        }
    }

    /// SharePoint 用 AuthConfig を生成
    pub fn from_sharepoint_config(sp: &Option<super::config::SharePointConfig>) -> Self {
        match sp {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: SHAREPOINT_SCOPES.iter().map(|s| s.to_string()).collect(),
                service_type: ServiceType::SharePoint,
            },
            None => Self::default(),
        }
    }

    /// OneDrive for Business 用 AuthConfig を生成
    pub fn from_onedrive_business_config(od: &Option<super::config::OneDriveConfig>) -> Self {
        match od {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: ONEDRIVE_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDriveBusiness,
            },
            None => Self {
                scopes: ONEDRIVE_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDriveBusiness,
                ..Self::default()
            },
        }
    }

    /// Microsoft Business (SharePoint + OneDrive for Business) 統合 AuthConfig を生成
    /// SharePoint の client_id / tenant_id を使用し、両サービスのスコープをまとめてリクエストする
    pub fn from_microsoft_business_config(sp: &Option<super::config::SharePointConfig>) -> Self {
        match sp {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                tenant_id: resolve_tenant_id(&c.tenant_id),
                scopes: MICROSOFT_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::SharePoint,
            },
            None => Self {
                scopes: MICROSOFT_BUSINESS_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                ..Self::default()
            },
        }
    }

    /// OneDrive Personal (MSA) 用 AuthConfig を生成
    /// MSA は tenant_id に関わらず "consumers" エンドポイントを使用する
    pub fn from_onedrive_personal_config(od: &Option<super::config::OneDriveConfig>) -> Self {
        match od {
            Some(c) => Self {
                client_id: resolve_client_id(&c.client_id),
                client_secret: None,
                // MSA は OneDriveConfig の tenant_id を無視して "consumers" に固定
                tenant_id: DEFAULT_TENANT_ID.to_string(),
                scopes: ONEDRIVE_PERSONAL_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDrivePersonal,
            },
            None => Self {
                scopes: ONEDRIVE_PERSONAL_SCOPES
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                service_type: ServiceType::OneDrivePersonal,
                ..Self::default()
            },
        }
    }

    /// Google Drive 用 AuthConfig を生成する（Bring-your-own credentials）。
    ///
    /// Google の「デスクトップアプリ」型 OAuth は PKCE を用いても token 交換に
    /// `client_secret` が必須で、仕様上 secret をドロップできない。そのため NextFiler は
    /// 公式 secret を同梱せず、ユーザーが自分の GCP プロジェクトで発行した
    /// `client_id` / `client_secret` を登録する方式を採る。
    ///
    /// 未設定でも他サービスのような `DEFAULT_CLIENT_ID`（Microsoft の GUID）へは
    /// フォールバックしない（Google では無意味なため）。未設定時は空の `client_id` と
    /// `None` の secret を持つ「未構成」状態となり、[`AuthConfig::is_ready`] が `false` を返す。
    pub fn for_google_drive(client_id: Option<String>, client_secret: Option<String>) -> Self {
        Self {
            client_id: normalize_optional(&client_id).unwrap_or_default(),
            client_secret: normalize_optional(&client_secret),
            tenant_id: String::new(),
            scopes: GOOGLE_DRIVE_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::GoogleDrive,
        }
    }

    /// Box 用 AuthConfig を生成する（Bring-your-own credentials）。
    ///
    /// Box の OAuth 2.0 は confidential client（token 交換に `client_secret` 必須）で
    /// PKCE 非対応のため、Google Drive と同じく secret をドロップできない。NextFiler は
    /// 公式 secret を同梱せず、ユーザーが自分の Box アプリの `client_id` / `client_secret`
    /// を登録する方式を採る。未設定時は空の `client_id` と `None` の secret を持つ
    /// 「未構成」状態となり、[`AuthConfig::is_ready`] が `false` を返す。
    pub fn for_box(client_id: Option<String>, client_secret: Option<String>) -> Self {
        Self {
            client_id: normalize_optional(&client_id).unwrap_or_default(),
            client_secret: normalize_optional(&client_secret),
            tenant_id: String::new(),
            scopes: BOX_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::Box,
        }
    }

    /// pCloud 用 AuthConfig を生成する（#2534）。
    ///
    /// 埋め込みの [`PCLOUD_CLIENT_ID`] だけで動く（secret 無しのトークンフロー）。pCloud の
    /// 権限はアプリ登録で決まり、authorize にスコープの引数は無いので `scopes` は空。
    pub fn for_pcloud() -> Self {
        Self {
            client_id: PCLOUD_CLIENT_ID.to_string(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: Vec::new(),
            service_type: ServiceType::PCloud,
        }
    }

    /// 対話的ログインに必要な資格情報が揃っているか。
    ///
    /// Google Drive / Box は BYO 方式のため `client_id` と `client_secret` の両方が必須。
    /// Dropbox も BYO 方式だが PKCE で secret を持たないので `client_id` だけが必須（#2821）。
    /// その他のサービスは埋め込みの `client_id` ＋ PKCE で動作するため常に `true`。
    pub fn is_ready(&self) -> bool {
        match self.service_type {
            ServiceType::GoogleDrive | ServiceType::Box => {
                !self.client_id.is_empty() && self.client_secret.is_some()
            }
            ServiceType::Dropbox => !self.client_id.is_empty(),
            _ => true,
        }
    }

    /// Dropbox 用 AuthConfig を生成する（Bring-your-own app key）。
    ///
    /// Dropbox はパブリッククライアント＋PKCE フローのため `client_secret` を送らない
    /// （`OAuthTokenProvider` は `client_secret` が `None` のとき secret 非送信の PKCE 経路に乗る）。
    ///
    /// NextFiler は Dropbox 用の app key を同梱しない。`client_id` が未設定・空文字・空白のみなら
    /// 空のまま「未構成」とし、[`AuthConfig::is_ready`] が `false` を返す（#2821）。以前は
    /// `DEFAULT_CLIENT_ID` へ倒していたが、これは Microsoft のアプリ登録 GUID で、Dropbox は
    /// `unknown_client_id` で拒否する（2026-10-27 実測）。
    pub fn from_dropbox_config(db: &Option<super::config::DropboxConfig>) -> Self {
        Self {
            client_id: normalize_optional(&db.as_ref().and_then(|c| c.client_id.clone()))
                .unwrap_or_default(),
            client_secret: None,
            tenant_id: String::new(),
            scopes: DROPBOX_SCOPES.iter().map(|s| s.to_string()).collect(),
            service_type: ServiceType::Dropbox,
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            client_id: DEFAULT_CLIENT_ID.to_string(),
            client_secret: None,
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            scopes: MICROSOFT_BUSINESS_SCOPES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            service_type: ServiceType::SharePoint,
        }
    }
}

/// アクセストークン（方式非依存）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    #[serde(with = "system_time_serde")]
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    #[serde(default)]
    pub organization_name: Option<String>,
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
    /// 対話的ログイン（ブラウザー起動等）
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{OneDriveConfig, SharePointConfig};

    #[test]
    fn test_service_type_default_is_sharepoint() {
        assert_eq!(ServiceType::default(), ServiceType::SharePoint);
    }

    #[test]
    fn test_auth_config_default_is_sharepoint() {
        let config = AuthConfig::default();
        assert_eq!(config.service_type, ServiceType::SharePoint);
        // デフォルトは MICROSOFT_BUSINESS_SCOPES（SharePoint + OneDrive Business 統合）
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_microsoft_business_config_none() {
        let config = AuthConfig::from_microsoft_business_config(&None);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
        // 両サービスのスコープを含む
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_microsoft_business_config_some() {
        let sp = Some(SharePointConfig {
            client_id: Some("mb-client".to_string()),
            tenant_id: Some("mb-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_microsoft_business_config(&sp);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, "mb-client");
        assert_eq!(config.tenant_id, "mb-tenant");
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(config.scopes.iter().any(|s| s == "offline_access"));
    }

    #[test]
    fn test_from_sharepoint_config_none() {
        let config = AuthConfig::from_sharepoint_config(&None);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }

    #[test]
    fn test_from_sharepoint_config_some() {
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("sp-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.service_type, ServiceType::SharePoint);
        assert_eq!(config.client_id, "sp-client");
        assert_eq!(config.tenant_id, "sp-tenant");
        assert!(config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_business_config_none() {
        let config = AuthConfig::from_onedrive_business_config(&None);
        assert_eq!(config.service_type, ServiceType::OneDriveBusiness);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
        assert_ne!(config.tenant_id, "consumers");
    }

    #[test]
    fn test_from_onedrive_business_config_some() {
        let od = Some(OneDriveConfig {
            client_id: Some("od-client".to_string()),
            tenant_id: Some("od-tenant".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_business_config(&od);
        assert_eq!(config.service_type, ServiceType::OneDriveBusiness);
        assert_eq!(config.client_id, "od-client");
        assert_eq!(config.tenant_id, "od-tenant");
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_personal_config_none() {
        let config = AuthConfig::from_onedrive_personal_config(&None);
        assert_eq!(config.service_type, ServiceType::OneDrivePersonal);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite"));
        assert!(config.scopes.iter().any(|s| s == "User.Read"));
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
    }

    #[test]
    fn test_onedrive_personal_scopes_are_graph_scopes() {
        let config = AuthConfig::from_onedrive_personal_config(&None);
        assert!(config.scopes.iter().any(|s| s == "Files.ReadWrite"));
        assert!(config.scopes.iter().any(|s| s == "User.Read"));
        assert!(config.scopes.iter().any(|s| s == "offline_access"));
        // Business 専用スコープは含まれない
        assert!(!config.scopes.iter().any(|s| s == "Files.ReadWrite.All"));
        assert!(!config.scopes.iter().any(|s| s == "Sites.ReadWrite.All"));
    }

    #[test]
    fn test_from_onedrive_personal_config_ignores_tenant_id() {
        // MSA は OneDriveConfig の tenant_id を無視して "consumers" を使う
        let od = Some(OneDriveConfig {
            client_id: Some("msa-client".to_string()),
            tenant_id: Some("should-be-ignored".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_personal_config(&od);
        assert_eq!(config.service_type, ServiceType::OneDrivePersonal);
        assert_eq!(config.client_id, "msa-client");
        assert_ne!(config.tenant_id, "should-be-ignored");
    }

    /// Dropbox のスコープは**共有リンクの解決まで含めて**要求する（#1806）。
    ///
    /// `sharing.read` を落とすと `sharing/get_shared_link_metadata` が 401 になり、共有リンクは
    /// 「認証の期限が切れました」で止まったまま何度ログインし直しても直らない——スコープは
    /// 認可リクエストで要求したものしか付かないので、症状からは原因に辿り着けない。
    #[test]
    fn dropbox_scopes_cover_reading_writing_and_shared_links() {
        let config = AuthConfig::from_dropbox_config(&None);
        for scope in [
            "files.content.read",
            "files.content.write",
            "files.metadata.read",
            "sharing.read",
        ] {
            assert!(
                config.scopes.iter().any(|s| s == scope),
                "Dropbox のスコープに {scope} が要る"
            );
        }
    }

    /// app key を書いていない Dropbox は「未構成」になる（#2821）。`DEFAULT_CLIENT_ID` は
    /// Microsoft のアプリ登録 GUID で、Dropbox は `unknown_client_id` で拒否するので、そこへ
    /// 倒すとブラウザーに Dropbox のエラーが出るだけで未構成の案内が出ない。
    #[test]
    fn test_from_dropbox_config_without_client_id_is_not_ready() {
        let section_without_key = Some(crate::domain::config::DropboxConfig {
            client_id: None,
            enabled: Some(true),
        });
        for (name, db) in [("no section", None), ("no key", section_without_key)] {
            let config = AuthConfig::from_dropbox_config(&db);
            assert_eq!(config.service_type, ServiceType::Dropbox, "{name}");
            assert!(config.client_id.is_empty(), "{name}");
            assert_ne!(config.client_id, DEFAULT_CLIENT_ID, "{name}");
            assert!(!config.is_ready(), "{name}");
            // PKCE フローのため client_secret は常に送らない
            assert_eq!(config.client_secret, None, "{name}");
        }
    }

    #[test]
    fn test_from_dropbox_config_uses_configured_client_id_without_secret() {
        let db = Some(crate::domain::config::DropboxConfig {
            client_id: Some("db-app-key".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_dropbox_config(&db);
        assert_eq!(config.client_id, "db-app-key");
        // config に app key を指定しても secret は持たない（PKCE）
        assert_eq!(config.client_secret, None);
        // secret が無くても app key だけでログインを始められる
        assert!(config.is_ready());
        assert!(config.scopes.iter().any(|s| s == "files.content.read"));
    }

    #[test]
    fn test_from_dropbox_config_trims_configured_client_id() {
        let db = Some(crate::domain::config::DropboxConfig {
            client_id: Some("  db-app-key  ".to_string()),
            enabled: None,
        });
        assert_eq!(AuthConfig::from_dropbox_config(&db).client_id, "db-app-key");
    }

    /// config から `client_id` を読む全経路で、空文字・空白のみの解決結果を固定する（#2819）。
    /// 既定の client_id で動くサービスは `DEFAULT_CLIENT_ID` へ、BYO 方式（GD / Box / Dropbox）は
    /// 未構成へ倒す（Dropbox は #2821 で BYO 側へ移した）。
    #[test]
    fn test_blank_client_id_resolves_per_provider() {
        for blank in ["", "   "] {
            let id = || Some(blank.to_string());
            let sp = Some(SharePointConfig {
                client_id: id(),
                tenant_id: None,
                enabled: None,
            });
            let od = Some(OneDriveConfig {
                client_id: id(),
                tenant_id: None,
                enabled: None,
            });
            let db = Some(crate::domain::config::DropboxConfig {
                client_id: id(),
                enabled: None,
            });
            for (name, config) in [
                ("sharepoint", AuthConfig::from_sharepoint_config(&sp)),
                (
                    "microsoft_business",
                    AuthConfig::from_microsoft_business_config(&sp),
                ),
                (
                    "onedrive_business",
                    AuthConfig::from_onedrive_business_config(&od),
                ),
                (
                    "onedrive_personal",
                    AuthConfig::from_onedrive_personal_config(&od),
                ),
            ] {
                assert_eq!(config.client_id, DEFAULT_CLIENT_ID, "{name} / {blank:?}");
            }
            for (name, config) in [
                (
                    "google_drive",
                    AuthConfig::for_google_drive(id(), Some("s".to_string())),
                ),
                ("box", AuthConfig::for_box(id(), Some("s".to_string()))),
                ("dropbox", AuthConfig::from_dropbox_config(&db)),
            ] {
                assert!(config.client_id.is_empty(), "{name} / {blank:?}");
                assert!(!config.is_ready(), "{name} / {blank:?}");
            }
        }
    }

    #[test]
    fn test_for_google_drive_with_credentials_is_ready() {
        let config = AuthConfig::for_google_drive(
            Some("gd-client".to_string()),
            Some("gd-secret".to_string()),
        );
        assert_eq!(config.service_type, ServiceType::GoogleDrive);
        assert_eq!(config.client_id, "gd-client");
        assert_eq!(config.client_secret, Some("gd-secret".to_string()));
        assert!(config.is_ready());
        // Google は token 交換に secret が必須のため scopes に drive を含む
        assert!(
            config
                .scopes
                .iter()
                .any(|s| s == "https://www.googleapis.com/auth/drive")
        );
    }

    #[test]
    fn test_for_google_drive_missing_secret_is_not_ready() {
        let config = AuthConfig::for_google_drive(Some("gd-client".to_string()), None);
        assert_eq!(config.client_id, "gd-client");
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_google_drive_missing_client_id_is_not_ready() {
        let config = AuthConfig::for_google_drive(None, Some("gd-secret".to_string()));
        // MS の DEFAULT_CLIENT_ID へはフォールバックしない
        assert!(config.client_id.is_empty());
        assert_ne!(config.client_id, DEFAULT_CLIENT_ID);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_google_drive_blank_values_are_unconfigured() {
        let config = AuthConfig::for_google_drive(Some("   ".to_string()), Some("".to_string()));
        assert!(config.client_id.is_empty());
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_with_credentials_is_ready() {
        let config = AuthConfig::for_box(
            Some("box-client".to_string()),
            Some("box-secret".to_string()),
        );
        assert_eq!(config.service_type, ServiceType::Box);
        assert_eq!(config.client_id, "box-client");
        assert_eq!(config.client_secret, Some("box-secret".to_string()));
        assert!(config.is_ready());
        assert!(config.scopes.iter().any(|s| s == "root_readwrite"));
    }

    #[test]
    fn test_for_box_missing_secret_is_not_ready() {
        let config = AuthConfig::for_box(Some("box-client".to_string()), None);
        assert_eq!(config.client_id, "box-client");
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_missing_client_id_is_not_ready() {
        let config = AuthConfig::for_box(None, Some("box-secret".to_string()));
        // MS の DEFAULT_CLIENT_ID へはフォールバックしない
        assert!(config.client_id.is_empty());
        assert_ne!(config.client_id, DEFAULT_CLIENT_ID);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_for_box_blank_values_are_unconfigured() {
        let config = AuthConfig::for_box(Some("   ".to_string()), Some("".to_string()));
        assert!(config.client_id.is_empty());
        assert_eq!(config.client_secret, None);
        assert!(!config.is_ready());
    }

    #[test]
    fn test_box_tenant_segment_is_empty() {
        let config = AuthConfig::for_box(Some("c".to_string()), Some("s".to_string()));
        assert_eq!(config.tenant_segment(), "");
    }

    #[test]
    fn test_non_google_service_is_always_ready() {
        // SharePoint 等は DEFAULT_CLIENT_ID + PKCE で動くため常に ready
        let config = AuthConfig::from_sharepoint_config(&None);
        assert!(config.is_ready());
    }

    #[test]
    fn test_tenant_segment_sharepoint_uses_tenant_id() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "contoso".to_string(),
            scopes: vec![],
            service_type: ServiceType::SharePoint,
        };
        assert_eq!(config.tenant_segment(), "contoso");
    }

    #[test]
    fn test_tenant_segment_onedrive_business_uses_tenant_id() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "mybiz".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDriveBusiness,
        };
        assert_eq!(config.tenant_segment(), "mybiz");
    }

    #[test]
    fn test_tenant_segment_onedrive_personal_uses_consumers() {
        let config = AuthConfig {
            client_id: "c".to_string(),
            client_secret: None,
            tenant_id: "anything".to_string(),
            scopes: vec![],
            service_type: ServiceType::OneDrivePersonal,
        };
        assert_eq!(config.tenant_segment(), "consumers");
    }

    #[test]
    fn test_normalize_optional_blank_is_none() {
        assert_eq!(normalize_optional(&None), None);
        assert_eq!(normalize_optional(&Some("".to_string())), None);
        assert_eq!(normalize_optional(&Some("   ".to_string())), None);
        assert_eq!(
            normalize_optional(&Some("  contoso  ".to_string())),
            Some("contoso".to_string())
        );
    }

    #[test]
    fn test_sharepoint_blank_tenant_falls_back_to_common() {
        // 過去の GUID を消した跡で tenant_id = "" が残っても common へ倒す
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.tenant_segment(), "common");
    }

    #[test]
    fn test_sharepoint_whitespace_tenant_falls_back_to_common() {
        let sp = Some(SharePointConfig {
            client_id: None,
            tenant_id: Some("   ".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }

    #[test]
    fn test_sharepoint_specific_tenant_passes_through() {
        // 特定テナント GUID を設定した場合はマルチテナントとしてそのまま使う
        let sp = Some(SharePointConfig {
            client_id: Some("sp-client".to_string()),
            tenant_id: Some("11111111-2222-3333-4444-555555555555".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_sharepoint_config(&sp);
        assert_eq!(config.tenant_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(
            config.tenant_segment(),
            "11111111-2222-3333-4444-555555555555"
        );
    }

    #[test]
    fn test_onedrive_business_blank_tenant_falls_back_to_common() {
        let od = Some(OneDriveConfig {
            client_id: Some("od-client".to_string()),
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_onedrive_business_config(&od);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
    }

    #[test]
    fn test_microsoft_business_blank_tenant_falls_back_to_common() {
        let sp = Some(SharePointConfig {
            client_id: None,
            tenant_id: Some("".to_string()),
            enabled: None,
        });
        let config = AuthConfig::from_microsoft_business_config(&sp);
        assert_eq!(config.tenant_id, DEFAULT_TENANT_ID);
        assert_eq!(config.client_id, DEFAULT_CLIENT_ID);
    }
}
