//! Seafile 接続情報の永続化（#2537）。
//!
//! 接続メタデータ（非秘匿）は汎用 [`JsonConnectionProfileStore`]（`connections/seafile.json`）へ、
//! 資格情報（API トークン）は汎用 [`DpapiCredentialStore`]（`<credential_key>.dat`）へ DPAPI
//! 暗号化して委譲する。S3 のリポジトリと同型。
//!
//! `seafile://`（HTTPS）と `seafilehttp://`（平文）の両プロファイルは 1 つの JSON に同居し、各要素の
//! `scheme` と `credential_key`（scheme を含む）で区別する。

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// Seafile プロファイル JSON のスキーム名（保存ファイル名 `connections/seafile.json` の基）。
/// 個々のプロファイルの `scheme` は `"seafile"` / `"seafilehttp"`。
pub(crate) const SEAFILE_STORE_SCHEME: &str = "seafile";

/// Seafile 接続情報の永続化リポジトリ。
pub struct SeafileConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for SeafileConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SeafileConnectionRepository {
    /// 既定の保存先（`<data_dir>/nextfiler/connections/seafile.json` と DPAPI 既定パス）を使う。
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(SEAFILE_STORE_SCHEME),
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

    /// 資格情報（API トークン）を DPAPI で暗号化して保存する。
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
                    "Failed to load the Seafile credential for {}: {}",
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
        assert_eq!(repo.load_all().len(), 1, "同一接続先は 1 件に上書き");

        repo.delete_profile(&profile).unwrap();
        assert!(repo.load_all().is_empty());
    }

    /// 同じサーバーでも利用者が違えば別の接続（credential key も分かれる）。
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
