//! MEGA 接続情報の永続化（#2536）。
//!
//! 接続メタデータ（非秘匿）は汎用 [`JsonConnectionProfileStore`]（`connections/mega.json`）へ、
//! 資格情報（保存したセッション）は汎用 [`DpapiCredentialStore`]（`<credential_key>.dat`）へ DPAPI
//! 暗号化して委譲する。Seafile のリポジトリと同型。

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// MEGA プロファイル JSON のスキーム名（保存ファイル名 `connections/mega.json` の基）。
pub(crate) const MEGA_STORE_SCHEME: &str = "mega";

/// MEGA 接続情報の永続化リポジトリ。
pub struct MegaConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for MegaConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl MegaConnectionRepository {
    /// 既定の保存先（`<data_dir>/nextfiler/connections/mega.json` と DPAPI 既定パス）を使う。
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(MEGA_STORE_SCHEME),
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

    /// 同一接続先のプロファイルを一覧から取り除いて保存する。該当が無ければ書き込まない（冪等）。
    pub fn delete_profile(&self, profile: &ConnectionProfile) -> Result<(), AppError> {
        let mut profiles = self.load_all();
        let before = profiles.len();
        profiles.retain(|p| !p.same_endpoint(profile));
        if profiles.len() == before {
            return Ok(());
        }
        self.save_all(&profiles)
    }

    /// 資格情報（保存したセッション）を DPAPI で暗号化して保存する。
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
                    "Failed to load the MEGA credential for {}: {}",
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
        assert_eq!(repo.load_all().len(), 1, "同一接続先は 1 件に上書き");

        repo.delete_profile(&profile).unwrap();
        assert!(repo.load_all().is_empty());
    }

    /// ログイン名が違えば別の接続（credential key も分かれる）。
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
