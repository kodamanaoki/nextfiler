use crate::domain::auth::AuthToken;
use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialKind, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};
use serde::Deserialize;
use std::path::PathBuf;

/// SMB のスキーム名。
const SMB_SCHEME: &str = "smb";

/// 旧・接続設定メタデータの保存先（`smb_connections.json`）。新形式へ移行するために読む。
fn default_legacy_connections_path() -> PathBuf {
    let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("nextfiler");
    path.push("smb_connections.json");
    path
}

/// 旧 `smb_connections.json` の 1 エントリ。移行時のデシリアライズにのみ使う。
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
        // username があれば資格情報（パスワード）を保存していたとみなす。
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

/// SMB 接続情報の永続化を担当するリポジトリ。
///
/// 接続メタデータは汎用 [`JsonConnectionProfileStore`]（`connections/smb.json`）へ、パスワードは
/// 汎用 [`DpapiCredentialStore`]（`smb_<server>_<share>.dat`）へ委譲する。旧 `smb_connections.json`
/// および旧パスワード形式（`AuthToken.access_token` へパスワードを詰めた JSON）からは、初回アクセス
/// 時に新形式へ遅延移行する。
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

    /// テスト用: プロファイル JSON と旧 JSON のパスを注入する。
    #[cfg(test)]
    pub fn with_paths(profiles_path: PathBuf, legacy_path: PathBuf) -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::with_path(profiles_path),
            legacy_profiles_path: legacy_path,
        }
    }

    /// 新形式のプロファイルがまだ無く、旧 `smb_connections.json` があれば移行する。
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

    /// 保存済み接続プロファイルの一覧を返す。旧形式があれば移行してから読む。
    pub fn load_all(&self) -> Vec<ConnectionProfile> {
        self.migrate_legacy_profiles();
        self.profile_store.load_all()
    }

    /// プロファイル一覧を上書き保存する。
    pub fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.profile_store.save_all(profiles)
    }

    /// 資格情報を DPAPI で暗号化して保存する。
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// 保存済み資格情報を復号して返す。旧パスワード形式は新形式へ移行してから返す。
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
        if needs_migration
            && let Err(e) = store.save(&credential)
        {
            log::warn!("Failed to migrate legacy SMB password to Credential format: {}", e);
        }
        Some(credential)
    }

    /// 保存済み資格情報を削除する。
    pub fn delete_credential(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).delete()
    }

    /// 復号済みバイト列から [`Credential`] を取り出す（新旧両形式に対応）。
    ///
    /// 返り値の `bool` は「旧形式のため新形式へ書き戻す必要があるか」。旧 SMB パスワードは
    /// `AuthToken.access_token` にパスワードを詰めた JSON だったため、`profile` の username/domain
    /// と組み合わせて [`Credential::UsernamePassword`] を復元する。DPAPI 非依存の純粋関数。
    fn parse_credential_bytes(
        bytes: &[u8],
        profile: &ConnectionProfile,
    ) -> Option<(Credential, bool)> {
        // 新形式（Credential）を優先。
        if let Ok(credential) = serde_json::from_slice::<Credential>(bytes) {
            return Some((credential, false));
        }
        // 旧形式（AuthToken へパスワードを詰めた JSON）→ UsernamePassword へ復元。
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

    // ── load_all / save_all（プロファイル JSON） ──────────────────────────────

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

    // ── 旧 smb_connections.json からの移行 ────────────────────────────────────

    #[test]
    fn test_migrate_legacy_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("connections").join("smb.json");
        let legacy_path = dir.path().join("smb_connections.json");

        // 旧形式の JSON を書いておく。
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
        assert_eq!(loaded[0].credential_kind, Some(CredentialKind::UsernamePassword));

        // username 無しは credential_kind も None。
        assert_eq!(loaded[1].host, "srv2");
        assert!(loaded[1].username.is_none());
        assert!(loaded[1].credential_kind.is_none());

        // 新形式ファイルが作成されている。
        assert!(profiles_path.exists());
    }

    #[test]
    fn test_migration_skipped_when_new_format_exists() {
        let dir = tempfile::tempdir().unwrap();
        let profiles_path = dir.path().join("connections").join("smb.json");
        let legacy_path = dir.path().join("smb_connections.json");

        let repo = SmbConnectionRepository::with_paths(profiles_path.clone(), legacy_path.clone());
        // 新形式を先に保存する。
        repo.save_all(&[profile("newsrv", "share")]).unwrap();

        // 旧形式を後から置いても、新形式が優先され移行されない。
        std::fs::write(
            &legacy_path,
            r#"[{"server":"oldsrv","share":"old"}]"#,
        )
        .unwrap();

        let loaded = repo.load_all();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].host, "newsrv");
    }

    // ── parse_credential_bytes（新旧パスワード形式の判別） ────────────────────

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
        // 旧形式: AuthToken.access_token にパスワードを詰めた JSON。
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

        assert!(needs_migration, "旧形式は移行フラグが立つべき");
        match parsed {
            Credential::UsernamePassword {
                username,
                domain,
                password,
            } => {
                // profile の username / domain を使って復元する。
                assert_eq!(username, "user");
                assert_eq!(domain.as_deref(), Some("CORP"));
                assert_eq!(password, "old_password");
            }
            other => panic!("expected UsernamePassword, got {:?}", other.kind()),
        }
    }

    #[test]
    fn test_parse_garbage_bytes_returns_none() {
        let result = SmbConnectionRepository::parse_credential_bytes(
            b"not json",
            &profile("srv", "share"),
        );
        assert!(result.is_none());
    }

    // 実 DPAPI を用いた資格情報の往復は Windows の対話ユーザーが必要なため ignore。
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
