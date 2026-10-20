use crate::domain::auth::{AuthToken, TokenStorage};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::DpapiCredentialStore;

pub const STORAGE_KEY_SHAREPOINT: &str = "tokens";
pub const STORAGE_KEY_ONEDRIVE_BUSINESS: &str = "onedrive_business_token";
pub const STORAGE_KEY_ONEDRIVE_PERSONAL: &str = "onedrive_personal_token";
/// SharePoint + OneDrive for Business 統合トークン用キー
pub const STORAGE_KEY_MICROSOFT_BUSINESS: &str = "microsoft_business_token";
pub const STORAGE_KEY_GOOGLE_DRIVE: &str = "google_drive_token";
pub const STORAGE_KEY_DROPBOX: &str = "dropbox_token";
pub const STORAGE_KEY_BOX: &str = "box_token";
pub const STORAGE_KEY_PCLOUD: &str = "pcloud_token";

/// OAuth トークンを [`Credential::Oauth`] として汎用 [`DpapiCredentialStore`] へ保存する
/// 型付きファサード。
///
/// [`TokenStorage`] 実装として `AuthToken` を直接扱う既存の呼び出し側（`AuthService` の DI 境界、
/// 各 FS のテスト mock）との互換を保ちつつ、物理ストレージは汎用資格情報ストアへ統合する。
/// 読み込み時に旧来の「素の `AuthToken` JSON」形式を検出したら新形式（`Credential::Oauth`）へ
/// 書き戻す（遅延移行）。ファイル名（`<key>.dat`）は不変のため既存ログインは維持される。
pub struct DpapiTokenStorage {
    store: DpapiCredentialStore,
}

impl Default for DpapiTokenStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl DpapiTokenStorage {
    pub fn new() -> Self {
        Self::with_key(STORAGE_KEY_SHAREPOINT)
    }

    pub fn with_key(key: &str) -> Self {
        Self {
            store: DpapiCredentialStore::with_key(key),
        }
    }

    /// 復号済みバイト列から `AuthToken` を取り出す（新旧両形式に対応）。
    ///
    /// 返り値の `bool` は「旧形式のため新形式へ書き戻す必要があるか」。OAuth キーに別種の
    /// 資格情報が入っている異常時は `None`（＝トークン無し → 再ログイン誘導）を返す。DPAPI に
    /// 依存しない純粋関数のためユニットテスト可能。
    fn parse_token_bytes(bytes: &[u8]) -> Result<Option<(AuthToken, bool)>, AppError> {
        // 新形式（Credential::Oauth）を優先。
        if let Ok(credential) = serde_json::from_slice::<Credential>(bytes) {
            return Ok(match credential {
                Credential::Oauth(token) => Some((token, false)),
                other => {
                    log::warn!(
                        "Unexpected credential kind {:?} for OAuth token key; ignoring",
                        other.kind()
                    );
                    None
                }
            });
        }
        // 旧形式（素の AuthToken JSON）→ 移行対象。
        let token = serde_json::from_slice::<AuthToken>(bytes).map_err(|e| {
            AppError::AuthenticationError(format!("Failed to parse token file: {e}").into())
        })?;
        Ok(Some((token, true)))
    }
}

impl TokenStorage for DpapiTokenStorage {
    fn save(&self, token: &AuthToken) -> Result<(), AppError> {
        self.store.save(&Credential::Oauth(token.clone()))
    }

    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        let Some(bytes) = self.store.load_bytes()? else {
            return Ok(None);
        };
        let Some((token, needs_migration)) = Self::parse_token_bytes(&bytes)? else {
            return Ok(None);
        };
        // 旧形式なら新形式（Credential::Oauth）へ書き戻す（遅延移行）。
        if needs_migration && let Err(e) = self.store.save(&Credential::Oauth(token.clone())) {
            log::warn!("Failed to migrate legacy OAuth token to Credential format: {e}");
        }
        Ok(Some(token))
    }

    fn clear(&self) -> Result<(), AppError> {
        self.store.delete()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_token() -> AuthToken {
        AuthToken {
            access_token: "at".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at: None,
            user_display_name: Some("Alice".to_string()),
            user_email: Some("alice@example.com".to_string()),
            organization_name: None,
        }
    }

    #[test]
    fn test_new_uses_default_key() {
        let storage = DpapiTokenStorage::new();
        assert!(storage.store.file_path().ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_sharepoint() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_SHAREPOINT);
        assert!(storage.store.file_path().ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_onedrive_business() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        assert!(
            storage
                .store
                .file_path()
                .ends_with("onedrive_business_token.dat")
        );
    }

    #[test]
    fn test_with_key_onedrive_personal() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert!(
            storage
                .store
                .file_path()
                .ends_with("onedrive_personal_token.dat")
        );
    }

    #[test]
    fn test_keys_do_not_collide() {
        let sharepoint = DpapiTokenStorage::new();
        let onedrive_biz = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        let onedrive_personal = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert_ne!(sharepoint.store.file_path(), onedrive_biz.store.file_path());
        assert_ne!(
            sharepoint.store.file_path(),
            onedrive_personal.store.file_path()
        );
        assert_ne!(
            onedrive_biz.store.file_path(),
            onedrive_personal.store.file_path()
        );
    }

    // ── parse_token_bytes: 新旧フォーマットの判別・移行フラグ ─────────────────

    #[test]
    fn test_parse_new_format_credential_oauth() {
        // 新形式（Credential::Oauth）は移行不要。
        let cred = Credential::Oauth(sample_token());
        let bytes = serde_json::to_vec(&cred).unwrap();
        let (token, needs_migration) = DpapiTokenStorage::parse_token_bytes(&bytes)
            .unwrap()
            .unwrap();
        assert_eq!(token, sample_token());
        assert!(!needs_migration);
    }

    #[test]
    fn test_parse_legacy_bare_auth_token_flags_migration() {
        // 旧形式（素の AuthToken JSON）は移行対象。
        let bytes = serde_json::to_vec(&sample_token()).unwrap();
        let (token, needs_migration) = DpapiTokenStorage::parse_token_bytes(&bytes)
            .unwrap()
            .unwrap();
        assert_eq!(token, sample_token());
        assert!(needs_migration, "旧形式は移行フラグが立つべき");
    }

    #[test]
    fn test_parse_unexpected_credential_kind_returns_none() {
        // OAuth キーに UsernamePassword が入っている異常時は None（再ログイン誘導）。
        let cred = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        };
        let bytes = serde_json::to_vec(&cred).unwrap();
        let result = DpapiTokenStorage::parse_token_bytes(&bytes).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_garbage_bytes_errors() {
        let result = DpapiTokenStorage::parse_token_bytes(b"not json at all");
        assert!(result.is_err());
    }

    // 実 DPAPI を用いた旧形式ファイルからの移行往復は対話ユーザーが必要なため ignore。
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_load_migrates_legacy_token_with_real_dpapi() {
        use crate::infrastructure::dpapi_crypto;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.dat");

        // 旧形式（素の AuthToken JSON を DPAPI 暗号化）を書き込む。
        let legacy_json = serde_json::to_vec(&sample_token()).unwrap();
        std::fs::write(&path, dpapi_crypto::encrypt(&legacy_json).unwrap()).unwrap();

        let storage = DpapiTokenStorage {
            store: DpapiCredentialStore::with_path(path.clone()),
        };
        // 読み込めること。
        assert_eq!(storage.load().unwrap(), Some(sample_token()));

        // 移行後は新形式（Credential::Oauth）で保存されていること。
        let bytes = dpapi_crypto::decrypt(&std::fs::read(&path).unwrap()).unwrap();
        assert!(matches!(
            serde_json::from_slice::<Credential>(&bytes).unwrap(),
            Credential::Oauth(_)
        ));
    }
}
