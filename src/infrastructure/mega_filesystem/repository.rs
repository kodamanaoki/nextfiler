//! Persistence of the MEGA connection information (#2536).
//!
//! The connection metadata (non-secret) is delegated to the generic [`JsonConnectionProfileStore`]
//! (`connections/mega.json`), and the credentials (the saved session) to the generic
//! [`DpapiCredentialStore`] (`<credential_key>.dat`), DPAPI-encrypted. It has the same shape as the
//! Seafile repository.

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// The scheme name of the MEGA profile JSON (the basis of the saved file name
/// `connections/mega.json`).
pub(crate) const MEGA_STORE_SCHEME: &str = "mega";

/// The repository that persists the MEGA connection information.
pub struct MegaConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for MegaConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaConnectionRepository {
    /// Uses the default destinations (`<data_dir>/nextfiler/connections/mega.json` and the default
    /// DPAPI path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(MEGA_STORE_SCHEME),
        }
    }

    /// For tests: injects the path of the profile JSON (the credential DPAPI keeps the default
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

    /// Overwrites and saves the profile list.
    pub fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.profile_store.save_all(profiles)
    }

    /// Adds the profile to the list (overwriting one for the same endpoint) and saves it.
    pub fn upsert_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        profiles.retain(|p| !p.same_endpoint(profile));
        profiles.push(profile.clone());
        self.save_all(&profiles)
    }

    /// Removes the profile for the same endpoint from the list and saves it. If there is none, it
    /// writes nothing (idempotent).
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// Encrypts the credentials (the saved session) with DPAPI and saves them.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credentials. Not saved or a decryption failure gives `None`.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load the MEGA credential for {}: {}",
                    profile.credential_key(),
                    e
                );
                None
            }
        }
    }

    /// Deletes the saved credentials.
    pub fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).delete()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::credential::CredentialKind;
    use crate::infrastructure::mega_filesystem::connections::endpoint_profile;

    #[test]
    fn test_profile_roundtrip_and_upsert() {
        let dir = tempfile::tempdir().unwrap();
        let repo = MegaConnectionRepository::with_profile_path(dir.path().join("mega.json"));

        assert!(repo.load_all().is_empty());
        let mut profile = endpoint_profile("a@example.com");
        profile.credential_kind = Some(CredentialKind::MegaSession);
        repo.upsert_profile(&profile).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        repo.upsert_profile(&profile).unwrap();
        assert_eq!(
            repo.load_all().len(),
            1,
            "the same endpoint is overwritten into one entry"
        );

        repo.delete_profile(&profile).unwrap();
        assert!(repo.load_all().is_empty());
    }

    /// A different sign-in name is a different connection (the credential key also differs).
    #[test]
    fn test_different_logins_are_distinct_connections() {
        let dir = tempfile::tempdir().unwrap();
        let repo = MegaConnectionRepository::with_profile_path(dir.path().join("mega.json"));
        let a = endpoint_profile("a@example.com");
        let b = endpoint_profile("b@example.com");
        repo.upsert_profile(&a).unwrap();
        repo.upsert_profile(&b).unwrap();
        assert_eq!(repo.load_all().len(), 2);
        assert_ne!(a.credential_key(), b.credential_key());
    }
}
