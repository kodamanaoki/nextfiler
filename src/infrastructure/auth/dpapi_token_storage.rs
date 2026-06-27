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

    pub(crate) fn encrypt(data: &[u8]) -> Result<Vec<u8>, AppError> {
        use windows::Win32::Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
        };
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| AppError::AuthenticationError(format!("DPAPI encrypt failed: {}", e)))?;
            let encrypted =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = windows::Win32::Foundation::LocalFree(Some(
                windows::Win32::Foundation::HLOCAL(output.pbData as _),
            ));
            Ok(encrypted)
        }
    }

    pub(crate) fn decrypt(data: &[u8]) -> Result<Vec<u8>, AppError> {
        use windows::Win32::Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        };
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| AppError::AuthenticationError(format!("DPAPI decrypt failed: {}", e)))?;
            let decrypted =
                std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = windows::Win32::Foundation::LocalFree(Some(
                windows::Win32::Foundation::HLOCAL(output.pbData as _),
            ));
            Ok(decrypted)
        }
    }
}

impl TokenStorage for DpapiTokenStorage {
    fn save(&self, token: &AuthToken) -> Result<(), AppError> {
        let json = serde_json::to_string(token)
            .map_err(|e| AppError::AuthenticationError(e.to_string()))?;
        let encrypted = Self::encrypt(json.as_bytes())?;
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
        let decrypted = Self::decrypt(&encrypted)?;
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
