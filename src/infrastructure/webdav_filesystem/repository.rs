//! Persistence of WebDAV connection information (#870).
//!
//! The connection metadata (non-secret) is delegated to the generic [`JsonConnectionProfileStore`]
//! (`connections/webdav.json`), and the credentials (passwords) are delegated, DPAPI-encrypted, to
//! the generic [`DpapiCredentialStore`] (`<credential_key>.dat`). The profiles of both `webdav://`
//! and `davs://` live in one JSON and are told apart by the `scheme` of each element (`"webdav"` /
//! `"davs"`) and by its `credential_key` (which contains the scheme).
//! It has the same shape as the FTP repository (certificate TOFU is handled separately by
//! [`crate::infrastructure::cert_tofu`]).

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// The scheme name of the WebDAV profile JSON (the basis of the saved file name
/// `connections/webdav.json`). The `scheme` of each profile is `"webdav"` / `"davs"`; this
/// constant is the name that bundles them in the store.
pub(crate) const WEBDAV_STORE_SCHEME: &str = "webdav";

/// The repository that persists WebDAV connection information. It handles profiles (plain-text
/// JSON) and credentials (DPAPI-encrypted).
pub struct WebDavConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for WebDavConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl WebDavConnectionRepository {
    /// Uses the default locations (`<data_dir>/nextfiler/connections/webdav.json` and the default
    /// DPAPI path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(WEBDAV_STORE_SCHEME),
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

    /// Removes the profile for the same endpoint from the list and saves it (deletion in the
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

    /// Encrypts the credentials with DPAPI and saves them.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credentials. Not saved or a decryption failure is `None`.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load WebDAV credential for {}: {}",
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

    fn profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
        ConnectionProfile {
            scheme: if secure { "davs" } else { "webdav" }.to_string(),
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
        let repo = WebDavConnectionRepository::with_profile_path(dir.path().join("webdav.json"));

        assert!(repo.load_all().is_empty());
        repo.upsert_profile(&profile("cloud.example.com", 443, "alice", true))
            .unwrap();
        assert_eq!(repo.load_all().len(), 1);

        // The same endpoint (scheme/host/port/path) is overwritten.
        repo.upsert_profile(&profile("cloud.example.com", 443, "bob", true))
            .unwrap();
        let all = repo.load_all();
        assert_eq!(
            all.len(),
            1,
            "the same endpoint is overwritten into one entry"
        );
        assert_eq!(all[0].username.as_deref(), Some("bob"));

        // webdav is a different scheme, i.e. a different endpoint.
        repo.upsert_profile(&profile("cloud.example.com", 443, "carol", false))
            .unwrap();
        assert_eq!(
            repo.load_all().len(),
            2,
            "webdav and davs are different endpoints"
        );
    }

    #[test]
    fn test_webdav_and_davs_have_distinct_credential_keys() {
        // Even with the same host/port, webdav and davs have different credential_keys (so the
        // credentials are not mixed up).
        let plain = profile("host", 443, "u", false);
        let secure = profile("host", 443, "u", true);
        assert_eq!(plain.credential_key(), "webdav_host_p443");
        assert_eq!(secure.credential_key(), "davs_host_p443");
        assert_ne!(plain.credential_key(), secure.credential_key());
    }
}
