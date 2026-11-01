//! Persistence of SFTP connection information (#539 Phase 2c).
//!
//! Connection metadata (not secret) is delegated to the generic [`JsonConnectionProfileStore`]
//! (`connections/sftp.json`), and credentials (password / private-key passphrase) are delegated,
//! DPAPI-encrypted, to the generic [`DpapiCredentialStore`] (`<credential_key>.dat`). Unlike SMB
//! there is no old format, so there is no legacy migration.

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// The scheme name of SFTP.
pub(crate) const SFTP_SCHEME: &str = "sftp";

/// The persistence repository for SFTP connection information. It handles profiles (plain JSON)
/// and credentials (DPAPI-encrypted).
pub struct SftpConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for SftpConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SftpConnectionRepository {
    /// Uses the default storage locations (`<data_dir>/nextfiler/connections/sftp.json` and the
    /// default DPAPI path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(SFTP_SCHEME),
        }
    }

    /// For tests: injects the path of the profile JSON (the credential DPAPI keeps its default
    /// path).
    #[cfg(test)]
    pub fn with_profile_path(path: std::path::PathBuf) -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::with_path(path),
        }
    }

    /// Returns the list of saved connection profiles.
    pub fn load_all(&self) -> Vec<ConnectionProfile> {
        self.profile_store.load_all()
    }

    /// Overwrites the saved profile list.
    pub fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.profile_store.save_all(profiles)
    }

    /// Adds a profile to the list (overwriting one for the same endpoint) and saves it.
    pub fn upsert_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        profiles.retain(|p| !p.same_endpoint(profile));
        profiles.push(profile.clone());
        self.save_all(&profiles)
    }

    /// Removes the profile of the same endpoint from the list and saves it (deletion in the
    /// connection management UI, #1329). Writes nothing if there is no match (idempotent).
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// Encrypts the credential with DPAPI and saves it.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credential. `None` if nothing is saved or decryption fails.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load SFTP credential for {}: {}",
                    profile.credential_key(),
                    e
                );
                None
            }
        }
    }

    /// Deletes the saved credential.
    pub fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).delete()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::credential::CredentialKind;

    fn profile(host: &str, port: u16, user: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: SFTP_SCHEME.to_string(),
            host: host.to_string(),
            port: Some(port),
            path: None,
            username: Some(user.to_string()),
            domain: None,
            display_name: None,
            credential_kind: Some(CredentialKind::UsernamePassword),
        }
    }

    #[test]
    fn test_profile_roundtrip_and_upsert() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SftpConnectionRepository::with_profile_path(dir.path().join("sftp.json"));

        assert!(repo.load_all().is_empty());
        repo.upsert_profile(&profile("host", 22, "alice")).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        // The same endpoint (host/port/path) is overwritten.
        repo.upsert_profile(&profile("host", 22, "bob")).unwrap();
        let all = repo.load_all();
        assert_eq!(
            all.len(),
            1,
            "the same endpoint is overwritten into one entry"
        );
        assert_eq!(all[0].username.as_deref(), Some("bob"));

        // A different port is a different endpoint.
        repo.upsert_profile(&profile("host", 2222, "carol"))
            .unwrap();
        assert_eq!(repo.load_all().len(), 2);
    }

    #[test]
    fn test_delete_profile_removes_only_the_matching_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SftpConnectionRepository::with_profile_path(dir.path().join("sftp.json"));

        repo.upsert_profile(&profile("a.example", 22, "alice"))
            .unwrap();
        repo.upsert_profile(&profile("b.example", 22, "bob"))
            .unwrap();
        // A different port on the same host is a different endpoint (it must not be deleted as
        // collateral).
        repo.upsert_profile(&profile("a.example", 2222, "alice"))
            .unwrap();
        assert_eq!(repo.load_all().len(), 3);

        repo.delete_profile(&profile("a.example", 22, "alice"))
            .unwrap();

        let rest = repo.load_all();
        assert_eq!(rest.len(), 2);
        assert!(
            rest.iter()
                .any(|p| p.host == "a.example" && p.port == Some(2222)),
            "the entry on the other port remains: {rest:?}"
        );
        assert!(rest.iter().any(|p| p.host == "b.example"));

        // The user name is not part of the identity, so a different one is still deleted as the
        // same endpoint.
        repo.delete_profile(&profile("b.example", 22, "carol"))
            .unwrap();
        assert!(!repo.load_all().iter().any(|p| p.host == "b.example"));
    }

    #[test]
    fn test_delete_profile_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SftpConnectionRepository::with_profile_path(dir.path().join("sftp.json"));
        repo.upsert_profile(&profile("host", 22, "alice")).unwrap();

        // Deleting a nonexistent entry is not an error and does not break the existing ones.
        repo.delete_profile(&profile("ghost", 22, "x")).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        repo.delete_profile(&profile("host", 22, "alice")).unwrap();
        assert!(repo.load_all().is_empty());
        // The second time succeeds too.
        repo.delete_profile(&profile("host", 22, "alice")).unwrap();
        assert!(repo.load_all().is_empty());
    }
}
