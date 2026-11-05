use crate::domain::auth::{AuthToken, TokenStorage};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::{AppError, ErrorDetail};
use crate::infrastructure::credential::DpapiCredentialStore;

pub const STORAGE_KEY_SHAREPOINT: &str = "tokens";
pub const STORAGE_KEY_ONEDRIVE_BUSINESS: &str = "onedrive_business_token";
pub const STORAGE_KEY_ONEDRIVE_PERSONAL: &str = "onedrive_personal_token";
/// Key for the combined SharePoint + OneDrive for Business token.
pub const STORAGE_KEY_MICROSOFT_BUSINESS: &str = "microsoft_business_token";
pub const STORAGE_KEY_GOOGLE_DRIVE: &str = "google_drive_token";
pub const STORAGE_KEY_DROPBOX: &str = "dropbox_token";
pub const STORAGE_KEY_BOX: &str = "box_token";
pub const STORAGE_KEY_PCLOUD: &str = "pcloud_token";

/// A typed facade that saves an OAuth token as [`Credential::Oauth`] into the general-purpose
/// [`DpapiCredentialStore`].
///
/// As a [`TokenStorage`] implementation it stays compatible with the existing callers that handle
/// `AuthToken` directly (the DI boundary of `AuthService`, the test mocks of each FS), while the
/// physical storage is unified into the general-purpose credentials store. When a read detects the
/// legacy "bare `AuthToken` JSON" format, it writes the token back in the new format
/// (`Credential::Oauth`) (lazy migration). The file name (`<key>.dat`) does not change, so existing
/// sign-ins are preserved.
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

    /// Extracts an `AuthToken` from the decrypted bytes (handles both the new and the legacy format).
    ///
    /// The returned `bool` is "whether the token must be written back in the new format because it
    /// was in the legacy format". In the abnormal case where the OAuth key holds a different kind of
    /// credentials, it returns `None` (= no token → prompt the user to sign in again). It is a pure
    /// function that does not depend on DPAPI, so it can be unit-tested.
    fn parse_token_bytes(bytes: &[u8]) -> Result<Option<(AuthToken, bool)>, AppError> {
        // The new format (Credential::Oauth) takes priority.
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
        // Legacy format (bare AuthToken JSON) → subject to migration.
        let token = serde_json::from_slice::<AuthToken>(bytes).map_err(|e| {
            AppError::AuthenticationError(ErrorDetail::key_with(
                "error-detail-token-file-unreadable",
                vec![("message", e.to_string())],
            ))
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
        // If it was the legacy format, write it back in the new format (Credential::Oauth) (lazy migration).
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

    // ── parse_token_bytes: telling the new and legacy formats apart, and the migration flag ──────

    #[test]
    fn test_parse_new_format_credential_oauth() {
        // The new format (Credential::Oauth) needs no migration.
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
        // The legacy format (bare AuthToken JSON) is subject to migration.
        let bytes = serde_json::to_vec(&sample_token()).unwrap();
        let (token, needs_migration) = DpapiTokenStorage::parse_token_bytes(&bytes)
            .unwrap()
            .unwrap();
        assert_eq!(token, sample_token());
        assert!(
            needs_migration,
            "the legacy format should raise the migration flag"
        );
    }

    #[test]
    fn test_parse_unexpected_credential_kind_returns_none() {
        // In the abnormal case where the OAuth key holds UsernamePassword, None (prompt a new sign-in).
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

    // The migration round trip from a legacy-format file with real DPAPI needs an interactive user,
    // so it is ignored.
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_load_migrates_legacy_token_with_real_dpapi() {
        use crate::infrastructure::dpapi_crypto;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.dat");

        // Write the legacy format (bare AuthToken JSON encrypted with DPAPI).
        let legacy_json = serde_json::to_vec(&sample_token()).unwrap();
        std::fs::write(&path, dpapi_crypto::encrypt(&legacy_json).unwrap()).unwrap();

        let storage = DpapiTokenStorage {
            store: DpapiCredentialStore::with_path(path.clone()),
        };
        // It must be readable.
        assert_eq!(storage.load().unwrap(), Some(sample_token()));

        // After the migration it must be stored in the new format (Credential::Oauth).
        let bytes = dpapi_crypto::decrypt(&std::fs::read(&path).unwrap()).unwrap();
        assert!(matches!(
            serde_json::from_slice::<Credential>(&bytes).unwrap(),
            Credential::Oauth(_)
        ));
    }
}
