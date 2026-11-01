use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use std::path::PathBuf;

/// A general-purpose store that saves a [`Credential`] to a local file as DPAPI-encrypted JSON.
///
/// One instance corresponds to one credential (key). The save destination is
/// `<data_dir>/nextfiler/<key>.dat`. It uses the same naming convention and the same DPAPI
/// primitive as the older OAuth tokens (`tokens.dat`, etc.) and SMB passwords
/// (`smb_<server>_<share>.dat`), so existing files can be read as they are and lazily migrated to
/// the new format ([`load_bytes`](Self::load_bytes)).
pub struct DpapiCredentialStore {
    file_path: PathBuf,
}

impl DpapiCredentialStore {
    /// Creates a store whose save destination is `<data_dir>/nextfiler/<key>.dat` for the given
    /// key.
    pub fn with_key(key: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push(format!("{}.dat", key));
        Self { file_path: path }
    }

    /// For tests: injects an arbitrary file path.
    #[cfg(test)]
    pub fn with_path(path: PathBuf) -> Self {
        Self { file_path: path }
    }

    /// For tests: refers to the save destination file path.
    #[cfg(test)]
    pub(crate) fn file_path(&self) -> &std::path::Path {
        &self.file_path
    }

    /// Returns the decrypted raw bytes. `None` if nothing is saved.
    ///
    /// A hook for taking out the raw data before it is parsed as the new format ([`Credential`]
    /// JSON), used to detect the old format (a bare `AuthToken` JSON, etc.) and migrate it to the
    /// new format.
    pub fn load_bytes(&self) -> Result<Option<Vec<u8>>, AppError> {
        if !self.file_path.exists() {
            return Ok(None);
        }
        let encrypted = std::fs::read(&self.file_path)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let decrypted = crate::infrastructure::dpapi_crypto::decrypt(&encrypted)?;
        Ok(Some(decrypted))
    }
}

impl CredentialStore for DpapiCredentialStore {
    fn save(&self, credential: &Credential) -> Result<(), AppError> {
        let json = serde_json::to_vec(credential)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        let encrypted = crate::infrastructure::dpapi_crypto::encrypt(&json)?;
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        std::fs::write(&self.file_path, encrypted)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))
    }

    fn load(&self) -> Result<Option<Credential>, AppError> {
        let Some(bytes) = self.load_bytes()? else {
            return Ok(None);
        };
        let credential = serde_json::from_slice(&bytes)
            .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        Ok(Some(credential))
    }

    fn delete(&self) -> Result<(), AppError> {
        if self.file_path.exists() {
            std::fs::remove_file(&self.file_path)
                .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_with_key_builds_dat_path() {
        let store = DpapiCredentialStore::with_key("smb_server_share");
        assert!(store.file_path.ends_with("smb_server_share.dat"));
    }

    #[test]
    fn test_load_bytes_nonexistent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.load_bytes().unwrap().is_none());
    }

    #[test]
    fn test_load_nonexistent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn test_delete_nonexistent_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("missing.dat"));
        assert!(store.delete().is_ok());
    }

    // The save/load/delete round trip using the real DPAPI needs an interactive Windows user, so it
    // is ignored.
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_save_load_delete_roundtrip_with_real_dpapi() {
        let dir = tempfile::tempdir().unwrap();
        let store = DpapiCredentialStore::with_path(dir.path().join("cred.dat"));

        let cred = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "s3cr3t".to_string(),
        };
        store.save(&cred).unwrap();
        assert_eq!(store.load().unwrap(), Some(cred));

        store.delete().unwrap();
        assert!(store.load().unwrap().is_none());
    }
}
