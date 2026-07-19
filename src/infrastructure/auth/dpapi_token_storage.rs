use crate::domain::auth::{AuthToken, TokenStorage};
use crate::domain::error::AppError;
use std::path::PathBuf;

pub const STORAGE_KEY_SHAREPOINT: &str = "tokens";
pub const STORAGE_KEY_ONEDRIVE_BUSINESS: &str = "onedrive_business_token";
pub const STORAGE_KEY_ONEDRIVE_PERSONAL: &str = "onedrive_personal_token";
/// SharePoint + OneDrive for Business 統合トークン用キー
pub const STORAGE_KEY_MICROSOFT_BUSINESS: &str = "microsoft_business_token";
pub const STORAGE_KEY_GOOGLE_DRIVE: &str = "google_drive_token";
pub const STORAGE_KEY_DROPBOX: &str = "dropbox_token";
pub const STORAGE_KEY_BOX: &str = "box_token";

#[derive(Default)]
pub struct DpapiTokenStorage {
    file_path: PathBuf,
}

impl DpapiTokenStorage {
    pub fn new() -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("tokens.dat");
        Self { file_path: path }
    }

    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self { file_path: path }
    }

}

impl TokenStorage for DpapiTokenStorage {
    fn save(&self, token: &AuthToken) -> Result<(), AppError> {
        let json = serde_json::to_string(token)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(json.as_bytes())?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))
    }

    fn load(&self) -> Result<Option<AuthToken>, AppError> {
        if !self.file_path.exists() {
            return Ok(None);
        }
        let encrypted = std::fs::read(&self.file_path)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        let decrypted = crate::infrastructure::dpapi_crypto::decrypt(&encrypted)?;
        let json = String::from_utf8(decrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        let token: AuthToken = serde_json::from_str(&json)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        Ok(Some(token))
    }

    fn clear(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_uses_default_key() {
        let storage = DpapiTokenStorage::new();
        assert!(storage.file_path.ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_sharepoint() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_SHAREPOINT);
        assert!(storage.file_path.ends_with("tokens.dat"));
    }

    #[test]
    fn test_with_key_onedrive_business() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        assert!(storage.file_path.ends_with("onedrive_business_token.dat"));
    }

    #[test]
    fn test_with_key_onedrive_personal() {
        let storage = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert!(storage.file_path.ends_with("onedrive_personal_token.dat"));
    }

    #[test]
    fn test_keys_do_not_collide() {
        let sharepoint = DpapiTokenStorage::new();
        let onedrive_biz = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_BUSINESS);
        let onedrive_personal = DpapiTokenStorage::with_key(STORAGE_KEY_ONEDRIVE_PERSONAL);
        assert_ne!(sharepoint.file_path, onedrive_biz.file_path);
        assert_ne!(sharepoint.file_path, onedrive_personal.file_path);
        assert_ne!(onedrive_biz.file_path, onedrive_personal.file_path);
    }
}
