//! Persistence of S3 connection information (#407).
//!
//! The connection metadata (non-secret) is delegated to the generic [`JsonConnectionProfileStore`]
//! (`connections/s3.json`), and the credentials (secret access key + region) to the generic
//! [`DpapiCredentialStore`] (`<credential_key>.dat`) with DPAPI encryption. It is of the same type
//! as the WebDAV repository.
//!
//! The profiles of both `s3://` (HTTPS) and `s3http://` (plain) coexist in one JSON and are
//! distinguished by the `scheme` of each element and by the `credential_key` (which includes the
//! scheme).

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// The scheme name of the S3 profile JSON (the basis of the saved file name
/// `connections/s3.json`). The `scheme` of an individual profile is `"s3"` / `"s3http"`.
pub(crate) const S3_STORE_SCHEME: &str = "s3";

/// The persistence repository of S3 connection information.
pub struct S3ConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for S3ConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl S3ConnectionRepository {
    /// Uses the default save locations (`<data_dir>/nextfiler/connections/s3.json` and the DPAPI
    /// default path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(S3_STORE_SCHEME),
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

    /// Adds the profile to the list (overwriting one for the same connection target) and saves.
    pub fn upsert_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        profiles.retain(|p| !p.same_endpoint(profile));
        profiles.push(profile.clone());
        self.save_all(&profiles)
    }

    /// Removes the profile for the same connection target from the list and saves (deletion in the
    /// connection management UI, #1329). If none matches, nothing is written (idempotent).
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// Encrypts the credentials with DPAPI and saves them.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credentials. `None` if not saved or decryption fails.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load the S3 credential for {}: {}",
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
    use crate::infrastructure::s3_filesystem::connections::endpoint_profile;

    #[test]
    fn test_profile_roundtrip_and_upsert() {
        let dir = tempfile::tempdir().unwrap();
        let repo = S3ConnectionRepository::with_profile_path(dir.path().join("s3.json"));

        assert!(repo.load_all().is_empty());
        let mut profile = endpoint_profile("s3.example.com", 443, "AKIA1", true);
        profile.credential_kind = Some(CredentialKind::AccessKey);
        repo.upsert_profile(&profile).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        // The same endpoint (scheme/host/port/access key) is overwritten.
        repo.upsert_profile(&profile).unwrap();
        assert_eq!(
            repo.load_all().len(),
            1,
            "the same connection target is overwritten into one entry"
        );
    }

    /// **Even on the same endpoint, a different access key is a different connection** (a work and
    /// a personal account must be registrable at the same time). The credential keys must also
    /// differ.
    #[test]
    fn test_different_access_keys_are_distinct_connections() {
        let dir = tempfile::tempdir().unwrap();
        let repo = S3ConnectionRepository::with_profile_path(dir.path().join("s3.json"));

        repo.upsert_profile(&endpoint_profile("s3.example.com", 443, "AKIA1", true))
            .unwrap();
        repo.upsert_profile(&endpoint_profile("s3.example.com", 443, "AKIA2", true))
            .unwrap();
        assert_eq!(
            repo.load_all().len(),
            2,
            "a different access key is a different connection"
        );

        assert_ne!(
            endpoint_profile("s3.example.com", 443, "AKIA1", true).credential_key(),
            endpoint_profile("s3.example.com", 443, "AKIA2", true).credential_key(),
        );
    }

    /// `s3://` (HTTPS) and `s3http://` (plain) are different endpoints, i.e. the credentials are not
    /// mixed up.
    #[test]
    fn test_secure_and_plain_have_distinct_credential_keys() {
        let plain = endpoint_profile("host", 443, "AKIA1", false);
        let secure = endpoint_profile("host", 443, "AKIA1", true);
        assert_eq!(plain.credential_key(), "s3http_host_p443_AKIA1");
        assert_eq!(secure.credential_key(), "s3_host_p443_AKIA1");
        assert_ne!(plain.credential_key(), secure.credential_key());
    }
}
