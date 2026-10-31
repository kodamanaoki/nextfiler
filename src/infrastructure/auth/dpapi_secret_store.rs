use crate::domain::error::AppError;
use std::path::PathBuf;

/// Key under which the Google Drive `client_secret` is stored.
pub const SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET: &str = "google_drive_client_secret";

/// Key under which the Box `client_secret` is stored.
pub const SECRET_KEY_BOX_CLIENT_SECRET: &str = "box_client_secret";

/// A general-purpose store that saves a secret string, encrypted with DPAPI, to a local file.
///
/// It keeps secrets that should not be written to config.toml in plain text — such as the Google
/// Drive `client_secret` (bring-your-own credentials) — encrypted with the DPAPI key bound to the
/// current Windows user. The encryption is shared with [`crate::infrastructure::dpapi_crypto`]
/// (the same `CryptProtectData` / `CryptUnprotectData`).
pub struct DpapiSecretStore {
    file_path: PathBuf,
}

impl DpapiSecretStore {
    /// Creates a store whose destination is `<data_dir>/nextfiler/<key>.dat` for the given key.
    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self { file_path: path }
    }

    /// Encrypts the secret string and saves it.
    pub fn save(&self, secret: &str) -> Result<(), AppError> {
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(secret.as_bytes())?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))
    }

    /// Decrypts and returns the saved secret string, or `None` if nothing is saved.
    pub fn load(&self) -> Result<Option<String>, AppError> {
        if !self.file_path.exists() {
            return Ok(None);
        }
        let encrypted = std::fs::read(&self.file_path)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let decrypted = crate::infrastructure::dpapi_crypto::decrypt(&encrypted)?;
        let secret = String::from_utf8(decrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        Ok(Some(secret))
    }

    /// Deletes the saved secret string. Does nothing if it does not exist.
    pub fn clear(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        Ok(())
    }
}

/// Resolves the Google Drive `client_secret` at startup.
///
/// The value in the DPAPI store takes priority; when nothing is saved there, the plain-text
/// `client_secret` of the old config.toml (`legacy_secret`) is migrated into the DPAPI store. The
/// returned `bool` tells whether a migration happened (i.e. whether the caller should save the
/// config again to remove the plain-text secret from the toml).
pub fn resolve_or_migrate_google_drive_secret(
    legacy_secret: Option<&str>,
) -> (Option<String>, bool) {
    let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
    if let Ok(Some(secret)) = store.load() {
        return (Some(secret), false);
    }
    // Not saved in DPAPI. If the old toml has a plain-text secret, migrate it to DPAPI.
    match legacy_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) => {
            if let Err(e) = store.save(secret) {
                log::warn!("Failed to migrate Google Drive client_secret to DPAPI: {e}");
                // Even if the migration fails, use the value for this session (do not save again).
                return (Some(secret.to_string()), false);
            }
            (Some(secret.to_string()), true)
        }
        None => (None, false),
    }
}

/// Resolves the Box `client_secret` at startup.
///
/// It follows the same policy as [`resolve_or_migrate_google_drive_secret`]: the value in the DPAPI
/// store takes priority, and when nothing is saved there, the plain-text `client_secret`
/// (`legacy_secret`) of the old config.toml is migrated into the DPAPI store. The returned `bool`
/// tells whether a migration happened (i.e. whether the caller should save the config again to
/// remove the plain-text secret from the toml).
pub fn resolve_or_migrate_box_secret(legacy_secret: Option<&str>) -> (Option<String>, bool) {
    let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
    if let Ok(Some(secret)) = store.load() {
        return (Some(secret), false);
    }
    // Not saved in DPAPI. If the old toml has a plain-text secret, migrate it to DPAPI.
    match legacy_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(secret) => {
            if let Err(e) = store.save(secret) {
                log::warn!("Failed to migrate Box client_secret to DPAPI: {e}");
                // Even if the migration fails, use the value for this session (do not save again).
                return (Some(secret.to_string()), false);
            }
            (Some(secret.to_string()), true)
        }
        None => (None, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_key_builds_dat_path() {
        let store = DpapiSecretStore::with_key(SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET);
        assert!(store.file_path.ends_with("google_drive_client_secret.dat"));
    }

    #[test]
    fn test_with_key_builds_box_dat_path() {
        let store = DpapiSecretStore::with_key(SECRET_KEY_BOX_CLIENT_SECRET);
        assert!(store.file_path.ends_with("box_client_secret.dat"));
    }
}
