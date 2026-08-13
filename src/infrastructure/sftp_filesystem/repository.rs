//! SFTP 接続情報の永続化（#539 Phase 2c）。
//!
//! 接続メタデータ（非秘匿）は汎用 [`JsonConnectionProfileStore`]（`connections/sftp.json`）へ、
//! 資格情報（パスワード／秘密鍵パスフレーズ）は汎用 [`DpapiCredentialStore`]
//! （`<credential_key>.dat`）へ DPAPI 暗号化して委譲する。SMB と違い旧形式が無いため
//! レガシー移行は持たない。

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// SFTP のスキーム名。
pub(crate) const SFTP_SCHEME: &str = "sftp";

/// SFTP 接続情報の永続化リポジトリ。プロファイル（JSON 平文）と資格情報（DPAPI 暗号化）を扱う。
pub struct SftpConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for SftpConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SftpConnectionRepository {
    /// 既定の保存先（`<data_dir>/nextfiler/connections/sftp.json` と DPAPI 既定パス）を使う。
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(SFTP_SCHEME),
        }
    }

    /// テスト用: プロファイル JSON のパスを注入する（資格情報 DPAPI は既定パスのまま）。
    #[cfg(test)]
    pub fn with_profile_path(path: std::path::PathBuf) -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::with_path(path),
        }
    }

    /// 保存済み接続プロファイルの一覧を返す。
    pub fn load_all(&self) -> Vec<ConnectionProfile> {
        self.profile_store.load_all()
    }

    /// プロファイル一覧を上書き保存する。
    pub fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        self.profile_store.save_all(profiles)
    }

    /// プロファイルを一覧へ追加（同一接続先は上書き）して保存する。
    pub fn upsert_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        profiles.retain(|p| !p.same_endpoint(profile));
        profiles.push(profile.clone());
        self.save_all(&profiles)
    }

    /// 同一接続先のプロファイルを一覧から取り除いて保存する（接続管理 UI の削除、#1329）。
    /// 該当が無ければ書き込まない（冪等）。
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// 資格情報を DPAPI で暗号化して保存する。
    pub fn save_credential(
        &self,
        profile: &ConnectionProfile,
        credential: &Credential,
    ) -> Result<(), AppError> {
        DpapiCredentialStore::with_key(&profile.credential_key()).save(credential)
    }

    /// 保存済み資格情報を復号して返す。未保存・復号失敗は `None`。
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

    /// 保存済み資格情報を削除する。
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

        // 同一エンドポイント（host/port/path）は上書き。
        repo.upsert_profile(&profile("host", 22, "bob")).unwrap();
        let all = repo.load_all();
        assert_eq!(all.len(), 1, "同一接続先は 1 件に上書き");
        assert_eq!(all[0].username.as_deref(), Some("bob"));

        // 別ポートは別エンドポイント。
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
        // 同じホストの別ポートは別エンドポイント（巻き添えで消えてはいけない）。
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
            "別ポートのエントリは残る: {rest:?}"
        );
        assert!(rest.iter().any(|p| p.host == "b.example"));

        // ユーザー名は identity ではないので、違っても同じエンドポイントとして消える。
        repo.delete_profile(&profile("b.example", 22, "carol"))
            .unwrap();
        assert!(!repo.load_all().iter().any(|p| p.host == "b.example"));
    }

    #[test]
    fn test_delete_profile_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SftpConnectionRepository::with_profile_path(dir.path().join("sftp.json"));
        repo.upsert_profile(&profile("host", 22, "alice")).unwrap();

        // 存在しないエントリの削除はエラーにならず、既存を壊さない。
        repo.delete_profile(&profile("ghost", 22, "x")).unwrap();
        assert_eq!(repo.load_all().len(), 1);

        repo.delete_profile(&profile("host", 22, "alice")).unwrap();
        assert!(repo.load_all().is_empty());
        // 2 回目も成功する。
        repo.delete_profile(&profile("host", 22, "alice")).unwrap();
        assert!(repo.load_all().is_empty());
    }
}
