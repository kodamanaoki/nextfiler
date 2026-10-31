//! Persistence of Seafile connection information (#2537).
//!
//! The connection metadata (not secret) is delegated to the generic
//! [`JsonConnectionProfileStore`] (`connections/seafile.json`), and the credentials (API token) to
//! the generic [`DpapiCredentialStore`] (`<credential_key>.dat`), encrypted with DPAPI. It has the
//! same shape as the S3 repository.
//!
//! The profiles of both `seafile://` (HTTPS) and `seafilehttp://` (plain) live together in one
//! JSON and are told apart by the `scheme` and the `credential_key` (which contains the scheme) of
//! each element.

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// The scheme name of the Seafile profile JSON (the basis of the saved file name
/// `connections/seafile.json`). The `scheme` of an individual profile is `"seafile"` /
/// `"seafilehttp"`.
pub(crate) const SEAFILE_STORE_SCHEME: &str = "seafile";

/// The repository that persists Seafile connection information.
pub struct SeafileConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for SeafileConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SeafileConnectionRepository {
    /// Uses the default storage locations (`<data_dir>/nextfiler/connections/seafile.json` and the
    /// default DPAPI path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(SEAFILE_STORE_SCHEME),
        }
    }

    /// For tests: injects the path of the profile JSON (the credentials DPAPI stays at the default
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

    /// Adds a profile to the list (overwriting one for the same connection target) and saves.
    pub fn upsert_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        profiles.retain(|p| !p.same_endpoint(profile));
        profiles.push(profile.clone());
        self.save_all(&profiles)
    }

    /// Removes the profile for the same connection target from the list and saves. Nothing is
    /// written if there is no match (idempotent).
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// Encrypts the credentials (API token) with DPAPI and saves them.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credentials. `None` if not saved or if decryption fails.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load the Seafile credential for {}: {}",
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
    use crate::infrastructure::seafile_filesystem::connections::endpoint_profile;

    #[test]
    fn test_profile_roundtrip_and_upsert() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SeafileConnectionRepository::with_profile_path(dir.path().join("seafile.json"));

        assert!(repo.load_all().is_empty());
        let mut profile = endpoint_profile("seafile.example.com", 443, "a@example.com", true);
        profile.credential_kind = Some(CredentialKind::ApiToken);
        repo.upsert_profile(&profile).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        repo.upsert_profile(&profile).unwrap();
        assert_eq!(
            repo.load_all().len(),
            1,
            "the same connection target is overwritten into one entry"
        );

        repo.delete_profile(&profile).unwrap();
        assert!(repo.load_all().is_empty());
    }

    /// Even on the same server, a different user is a different connection (the credential key
    /// differs too).
    #[test]
    fn test_different_users_are_distinct_connections() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SeafileConnectionRepository::with_profile_path(dir.path().join("seafile.json"));
        let a = endpoint_profile("h.example.com", 443, "a@example.com", true);
        let b = endpoint_profile("h.example.com", 443, "b@example.com", true);
        repo.upsert_profile(&a).unwrap();
        repo.upsert_profile(&b).unwrap();
        assert_eq!(repo.load_all().len(), 2);
        assert_ne!(a.credential_key(), b.credential_key());
    }
}
