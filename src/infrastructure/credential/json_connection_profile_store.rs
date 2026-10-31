use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::error::AppError;
use crate::infrastructure::json_file::{
    JsonReadFailure, guard_overwrite, read_json, write_json_atomically,
};
use std::path::PathBuf;

/// A general-purpose store that saves a list of [`ConnectionProfile`] as plain-text JSON.
///
/// It contains no secret part (passwords and the like are encrypted and saved separately by
/// [`super::DpapiCredentialStore`]), so plain text is fine. It is saved per scheme to
/// `<data_dir>/nextfiler/connections/<scheme>.json`.
pub struct JsonConnectionProfileStore {
    file_path: PathBuf,
}

impl JsonConnectionProfileStore {
    /// Uses `<data_dir>/nextfiler/connections/<scheme>.json` for the scheme name as the save
    /// destination.
    pub fn for_scheme(scheme: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("connections");
        path.push(format!("{}.json", scheme));
        Self { file_path: path }
    }

    /// Returns whether the save destination file exists (used to decide whether migration is
    /// needed).
    pub fn exists(&self) -> bool {
        self.file_path.exists()
    }

    /// For tests: injects an arbitrary file path.
    #[cfg(test)]
    pub fn with_path(path: PathBuf) -> Self {
        Self { file_path: path }
    }
}

impl ConnectionProfileStore for JsonConnectionProfileStore {
    fn load_all(&self) -> Vec<ConnectionProfile> {
        match read_json::<Vec<ConnectionProfile>>(&self.file_path) {
            Ok(Some(profiles)) => profiles,
            Ok(None) => Vec::new(),
            Err(JsonReadFailure::Read(e)) => {
                log::warn!(
                    "Failed to read connection profiles {:?}: {}",
                    self.file_path,
                    e
                );
                Vec::new()
            }
            Err(JsonReadFailure::Parse(e)) => {
                log::warn!(
                    "Failed to parse connection profiles {:?}: {}",
                    self.file_path,
                    e
                );
                Vec::new()
            }
        }
    }

    /// Checks the current file every time right before writing (this store has no cache and reads
    /// every time, so it carries over no decision made at startup; the same reason as
    /// tab_set_repository). If it is broken, it is set aside to `.invalid` before writing, and if
    /// it cannot be set aside, the original is left untouched and the write fails (#2875).
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        guard_overwrite::<Vec<ConnectionProfile>>(&self.file_path, "connection profiles")?;
        write_json_atomically(&self.file_path, profiles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::credential::CredentialKind;

    fn profile(scheme: &str, host: &str, share: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: None,
            path: Some(share.to_string()),
            username: Some("user".to_string()),
            domain: None,
            display_name: None,
            credential_kind: Some(CredentialKind::UsernamePassword),
        }
    }

    #[test]
    fn test_for_scheme_builds_path() {
        let store = JsonConnectionProfileStore::for_scheme("smb");
        assert!(
            store.file_path.ends_with("connections/smb.json")
                || store.file_path.ends_with("connections\\smb.json")
        );
    }

    #[test]
    fn test_load_all_nonexistent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));
        assert!(store.load_all().is_empty());
        assert!(!store.exists());
    }

    #[test]
    fn test_save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));

        let profiles = vec![
            profile("smb", "server1", "docs"),
            profile("smb", "server2", "data"),
        ];
        store.save_all(&profiles).unwrap();

        assert!(store.exists());
        let loaded = store.load_all();
        assert_eq!(loaded, profiles);
    }

    #[test]
    fn test_save_all_creates_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("connections")
            .join("smb.json");
        let store = JsonConnectionProfileStore::with_path(path.clone());

        store.save_all(&[profile("smb", "srv", "share")]).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_load_all_corrupt_json_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();

        let store = JsonConnectionProfileStore::with_path(path);
        assert!(store.load_all().is_empty());
    }

    #[test]
    fn test_save_empty_then_load_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));
        store.save_all(&[]).unwrap();
        assert!(store.load_all().is_empty());
    }

    #[test]
    fn save_all_preserves_corrupt_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();

        let store = JsonConnectionProfileStore::with_path(path);
        store.save_all(&[profile("smb", "srv", "share")]).unwrap();

        let backup = dir.path().join("smb.json.invalid");
        assert_eq!(std::fs::read(&backup).unwrap(), b"{not valid json");
        assert_eq!(store.load_all().len(), 1);
    }

    #[test]
    fn save_all_refuses_when_original_cannot_be_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // Block every set-aside destination name with a directory, so that setting aside fails.
        crate::infrastructure::json_file::block_all_backups(&path);

        let store = JsonConnectionProfileStore::with_path(path.clone());
        assert!(store.save_all(&[profile("smb", "srv", "share")]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
