//! Persistence of FTP / FTPS connection information (#871).
//!
//! Connection metadata (not secret) is delegated to the generic [`JsonConnectionProfileStore`]
//! (`connections/ftp.json`), and credentials (password) are delegated, DPAPI-encrypted, to the
//! generic [`DpapiCredentialStore`] (`<credential_key>.dat`). The profiles of both `ftp://` and
//! `ftps://` live in a single JSON, and are told apart by the `scheme` (`"ftp"` / `"ftps"`) and the
//! `credential_key` (which includes the scheme) of each element. Same shape as the SFTP repository
//! (instead of known_hosts, the certificate TOFU is handled separately by
//! [`crate::infrastructure::cert_tofu`]).

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// Scheme name of the FTP profile JSON (the basis of the saved file name `connections/ftp.json`).
/// The `scheme` of each profile is `"ftp"` / `"ftps"`; this constant is the bundling name of the
/// store.
pub(crate) const FTP_STORE_SCHEME: &str = "ftp";

/// Persistence repository of FTP / FTPS connection information. Handles profiles (plain JSON) and
/// credentials (DPAPI-encrypted).
pub struct FtpConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for FtpConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl FtpConnectionRepository {
    /// Uses the default save locations (`<data_dir>/nextfiler/connections/ftp.json` and the default
    /// DPAPI path).
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(FTP_STORE_SCHEME),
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

    /// Overwrites and saves the profile list.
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

    /// Decrypts and returns the saved credential. `None` if unsaved or decryption fails.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        match DpapiCredentialStore::with_key(&profile.credential_key()).load() {
            Ok(cred) => cred,
            Err(e) => {
                log::warn!(
                    "Failed to load FTP credential for {}: {}",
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

    fn profile(host: &str, port: u16, user: &str, secure: bool) -> ConnectionProfile {
        ConnectionProfile {
            scheme: if secure { "ftps" } else { "ftp" }.to_string(),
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
        let repo = FtpConnectionRepository::with_profile_path(dir.path().join("ftp.json"));

        assert!(repo.load_all().is_empty());
        repo.upsert_profile(&profile("host", 21, "alice", false))
            .unwrap();
        assert_eq!(repo.load_all().len(), 1);

        // The same endpoint (scheme/host/port/path) is overwritten.
        repo.upsert_profile(&profile("host", 21, "bob", false))
            .unwrap();
        let all = repo.load_all();
        assert_eq!(
            all.len(),
            1,
            "the same endpoint is overwritten into one entry"
        );
        assert_eq!(all[0].username.as_deref(), Some("bob"));

        // ftps is a different scheme, i.e. a different endpoint.
        repo.upsert_profile(&profile("host", 21, "carol", true))
            .unwrap();
        assert_eq!(
            repo.load_all().len(),
            2,
            "ftp and ftps are different endpoints"
        );
    }

    #[test]
    fn test_ftp_and_ftps_have_distinct_credential_keys() {
        // Even for the same host/port, ftp and ftps get different credential_keys (credentials are
        // not mixed up).
        let plain = profile("host", 21, "u", false);
        let secure = profile("host", 21, "u", true);
        assert_eq!(plain.credential_key(), "ftp_host_p21");
        assert_eq!(secure.credential_key(), "ftps_host_p21");
        assert_ne!(plain.credential_key(), secure.credential_key());
    }
}
