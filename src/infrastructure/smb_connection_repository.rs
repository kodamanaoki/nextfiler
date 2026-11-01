use crate::domain::auth::AuthToken;
use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialKind, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};
use serde::Deserialize;
use std::path::PathBuf;

/// The scheme name of SMB.
const SMB_SCHEME: &str = "smb";

/// The old storage location of the connection settings metadata (`smb_connections.json`). It is
/// read in order to migrate to the new format.
fn default_legacy_connections_path() -> PathBuf {
    let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("nextfiler");
    path.push("smb_connections.json");
    path
}

/// One entry of the old `smb_connections.json`. Used only for deserialization during migration.
#[derive(Deserialize)]
struct LegacySmbConnectionConfig {
    server: String,
    share: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    domain: Option<String>,
}

impl LegacySmbConnectionConfig {
    fn into_profile(self) -> ConnectionProfile {
        // If there is a username, it is assumed that a credential (password) had been saved.
        let credential_kind = self
            .username
            .as_ref()
            .map(|_| CredentialKind::UsernamePassword);
        ConnectionProfile {
            scheme: SMB_SCHEME.to_string(),
            host: self.server,
            port: None,
            path: Some(self.share),
            username: self.username,
            domain: self.domain,
            display_name: self.display_name,
            credential_kind,
        }
    }
}

/// The repository in charge of persisting SMB connection information.
///
/// The connection metadata is delegated to the generic [`JsonConnectionProfileStore`]
/// (`connections/smb.json`), and the password to the generic [`DpapiCredentialStore`]
/// (`smb_<server>_<share>.dat`). From the old `smb_connections.json` and the old password format
/// (JSON that packed the password into `AuthToken.access_token`), it migrates lazily to the new
/// format on first access.
pub struct SmbConnectionRepository {
    profile_store: JsonConnectionProfileStore,
    legacy_profiles_path: PathBuf,
}

impl Default for SmbConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SmbConnectionRepository {
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(SMB_SCHEME),
            legacy_profiles_path: default_legacy_connections_path(),
        }
    }

    /// For tests: injects the paths of the profile JSON and the old JSON.
    #[cfg(test)]
    pub fn with_paths(profiles_path: PathBuf, legacy_path: PathBuf) -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::with_path(profiles_path),
            legacy_profiles_path: legacy_path,
        }
    }

    /// If there is no new-format profile yet and the old `smb_connections.json` exists, migrates
    /// it.
    fn migrate_legacy_profiles(&self) {
        if self.profile_store.exists() {
            return;
        }
        if !self.legacy_profiles_path.exists() {
            return;
        }
        let json = match std::fs::read_to_string(&self.legacy_profiles_path) {
            Ok(json) => json,
            Err(e) => {
                log::warn!("Failed to read legacy smb_connections.json: {}", e);
                return;
            }
        };
        let legacy: Vec<LegacySmbConnectionConfig> = match serde_json::from_str(&json) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Failed to parse legacy smb_connections.json: {}", e);
                return;
            }
        };
        let profiles: Vec<ConnectionProfile> =
            legacy.into_iter().map(|c| c.into_profile()).collect();
        if let Err(e) = self.profile_store.save_all(&profiles) {
            log::warn!("Failed to migrate SMB connection profiles: {}", e);
        }
    }

    /// Returns the list of saved connection profiles. If the old format exists, migrates it before
    /// reading.
    pub fn load_all(&self) -> Vec<ConnectionProfile> {
        self.migrate_legacy_profiles();
        self.profile_store.load_all()
    }

    /// Overwrites and saves the profile list.
    pub fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.profile_store.save_all(profiles)
    }

    /// Encrypts the credential with DPAPI and saves it.
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// Decrypts and returns the saved credential. The old password format is migrated to the new
    /// format before it is returned.
    pub fn load_credential(&self, profile: &ConnectionProfile) -> Option<Credential> {
        let store = DpapiCredentialStore::with_key(&profile.credential_key());
        let bytes = match store.load_bytes() {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return None,
            Err(e) => {
                log::warn!(
                    "Failed to load SMB credential for {}: {}",
                    profile.credential_key(),
                    e
                );
                return None;
            }
        };
        let (credential, needs_migration) = Self::parse_credential_bytes(&bytes, profile)?;
        if needs_migration && let Err(e) = store.save(&credential) {
            log::warn!(
                "Failed to migrate legacy SMB password to Credential format: {}",
                e
            );
        }
        Some(credential)
    }

    /// Deletes the saved credential.
    pub fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).delete()
    }

    /// Extracts a [`Credential`] from the decrypted bytes (supports both the new and old formats).
    ///
    /// The returned `bool` is "whether it must be written back to the new format because it was the
    /// old format". The old SMB password was JSON that packed the password into
    /// `AuthToken.access_token`, so it is combined with the username/domain of `profile` to
    /// restore a [`Credential::UsernamePassword`]. A pure function independent of DPAPI.
    fn parse_credential_bytes(
        bytes: &[u8],
        profile: &ConnectionProfile,
    ) -> Option<(Credential, bool)> {
        // The new format (Credential) takes priority.
        if let Ok(credential) = serde_json::from_slice::<Credential>(bytes) {
            return Some((credential, false));
        }
        // The old format (JSON that packed the password into AuthToken) → restored to
        // UsernamePassword.
        if let Ok(token) = serde_json::from_slice::<AuthToken>(bytes) {
            let credential = Credential::UsernamePassword {
                username: profile.username.clone().unwrap_or_default(),
                domain: profile.domain.clone(),
                password: token.access_token,
            };
            return Some((credential, true));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(server: &str, share: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: SMB_SCHEME.to_string(),
            host: server.to_string(),
            port: None,
            path: Some(share.to_string()),
            username: Some("user".to_string()),
            domain: Some("CORP".to_string()),
            display_name: None,
            credential_kind: Some(CredentialKind::UsernamePassword),
        }
    }

    // ── load_all / save_all (profile JSON) ──────────────────────────────

    #[test]
    fn test_load_all_nonexistent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_paths(
            dir.path().join("connections").join("smb.json"),
            dir.path().join("smb_connections.json"),
        );
        assert!(repo.load_all().is_empty());
    }

    #[test]
    fn test_save_and_load_all_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_paths(
            dir.path().join("connections").join("smb.json"),
            dir.path().join("smb_connections.json"),
        );

        let profiles = vec![profile("server1", "docs"), profile("server2", "data")];
        repo.save_all(&profiles).unwrap();

        let loaded = repo.load_all();
        assert_eq!(loaded, profiles);
    }

    // ── Migration from the old smb_connections.json ────────────────────────────────────

    #[test]
    fn test_migrate_legacy_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("connections").join("smb.json");
        let legacy_path = dir.path().join("smb_connections.json");

        // Write old-format JSON beforehand.
        let legacy_json = r#"[
            {"server":"srv1","share":"docs","display_name":"Docs","username":"alice","domain":"CORP"},
            {"server":"srv2","share":"pub"}
        ]"#;
        std::fs::write(&legacy_path, legacy_json).unwrap();

        let repo = SmbConnectionRepository::with_paths(profiles_path.clone(), legacy_path);
        let loaded = repo.load_all();

        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].scheme, "smb");
        assert_eq!(loaded[0].host, "srv1");
        assert_eq!(loaded[0].path.as_deref(), Some("docs"));
        assert_eq!(loaded[0].username.as_deref(), Some("alice"));
        assert_eq!(loaded[0].domain.as_deref(), Some("CORP"));
        assert_eq!(loaded[0].display_name.as_deref(), Some("Docs"));
        assert_eq!(
            loaded[0].credential_kind,
            Some(CredentialKind::UsernamePassword)
        );

        // Without a username, credential_kind is also None.
        assert_eq!(loaded[1].host, "srv2");
        assert!(loaded[1].username.is_none());
        assert!(loaded[1].credential_kind.is_none());

        // The new-format file has been created.
        assert!(profiles_path.exists());
    }

    #[test]
    fn test_migration_skipped_when_new_format_exists() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("connections").join("smb.json");
        let legacy_path = dir.path().join("smb_connections.json");

        let repo = SmbConnectionRepository::with_paths(profiles_path.clone(), legacy_path.clone());
        // Save the new format first.
        repo.save_all(&[profile("newsrv", "share")]).unwrap();

        // Even if the old format is placed afterwards, the new format takes priority and no
        // migration happens.
        std::fs::write(&legacy_path, r#"[{"server":"oldsrv","share":"old"}]"#).unwrap();

        let loaded = repo.load_all();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].host, "newsrv");
    }

    // ── parse_credential_bytes (telling the new and old password formats apart) ──────────────

    #[test]
    fn test_parse_new_format_credential() {
        let cred = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "s3cr3t".to_string(),
        };
        let bytes = serde_json::to_vec(&cred).unwrap();
        let (parsed, needs_migration) =
            SmbConnectionRepository::parse_credential_bytes(&bytes, &profile("srv", "share"))
                .unwrap();
        assert_eq!(parsed, cred);
        assert!(!needs_migration);
    }

    #[test]
    fn test_parse_legacy_password_rebuilds_username_password() {
        // Old format: JSON that packed the password into AuthToken.access_token.
        let legacy_token = AuthToken {
            access_token: "old_password".to_string(),
            refresh_token: None,
            expires_at: None,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };
        let bytes = serde_json::to_vec(&legacy_token).unwrap();
        let prof = profile("srv", "share");
        let (parsed, needs_migration) =
            SmbConnectionRepository::parse_credential_bytes(&bytes, &prof).unwrap();

        assert!(
            needs_migration,
            "the old format must raise the migration flag"
        );
        match parsed {
            Credential::UsernamePassword {
                username,
                domain,
                password,
            } => {
                // Restore using the username / domain of profile.
                assert_eq!(username, "user");
                assert_eq!(domain.as_deref(), Some("CORP"));
                assert_eq!(password, "old_password");
            }
            other => panic!("expected UsernamePassword, got {:?}", other.kind()),
        }
    }

    #[test]
    fn test_parse_garbage_bytes_returns_none() {
        let result =
            SmbConnectionRepository::parse_credential_bytes(b"not json", &profile("srv", "share"));
        assert!(result.is_none());
    }

    // The round trip of a credential through real DPAPI needs an interactive Windows user, so it
    // is ignored.
    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_save_and_load_credential_roundtrip_with_real_dpapi() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_paths(
            dir.path().join("connections").join("smb.json"),
            dir.path().join("smb_connections.json"),
        );
        let prof = profile("dpapi_test_srv", "share");
        let cred = Credential::UsernamePassword {
            username: "user".to_string(),
            domain: Some("CORP".to_string()),
            password: "s3cr3t!".to_string(),
        };

        repo.save_credential(&prof, &cred).unwrap();
        assert_eq!(repo.load_credential(&prof), Some(cred));

        repo.delete_credential(&prof).unwrap();
        assert!(repo.load_credential(&prof).is_none());
    }
}
