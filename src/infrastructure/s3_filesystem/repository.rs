//! S3 接続情報の永続化（#407）。
//!
//! 接続メタデータ（非秘匿）は汎用 [`JsonConnectionProfileStore`]（`connections/s3.json`）へ、
//! 資格情報（シークレットアクセスキー＋リージョン）は汎用 [`DpapiCredentialStore`]
//! （`<credential_key>.dat`）へ DPAPI 暗号化して委譲する。WebDAV のリポジトリと同型。
//!
//! `s3://`（HTTPS）と `s3http://`（平文）の両プロファイルは 1 つの JSON に同居し、各要素の
//! `scheme` と `credential_key`（scheme を含む）で区別する。

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// S3 プロファイル JSON のスキーム名（保存ファイル名 `connections/s3.json` の基）。
/// 個々のプロファイルの `scheme` は `"s3"` / `"s3http"`。
pub(crate) const S3_STORE_SCHEME: &str = "s3";

/// S3 接続情報の永続化リポジトリ。
pub struct S3ConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for S3ConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl S3ConnectionRepository {
    /// 既定の保存先（`<data_dir>/nextfiler/connections/s3.json` と DPAPI 既定パス）を使う。
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(S3_STORE_SCHEME),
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
                    "Failed to load the S3 credential for {}: {}",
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

        // 同一エンドポイント（scheme/host/port/アクセスキー）は上書き。
        repo.upsert_profile(&profile).unwrap();
        assert_eq!(repo.load_all().len(), 1, "同一接続先は 1 件に上書き");
    }

    /// **同じエンドポイントでもアクセスキーが違えば別の接続**（仕事用と個人用の
    /// アカウントを同時に登録できる必要がある）。資格情報キーも分かれること。
    #[test]
    fn test_different_access_keys_are_distinct_connections() {
        let dir = tempfile::tempdir().unwrap();
        let repo = S3ConnectionRepository::with_profile_path(dir.path().join("s3.json"));

        repo.upsert_profile(&endpoint_profile("s3.example.com", 443, "AKIA1", true))
            .unwrap();
        repo.upsert_profile(&endpoint_profile("s3.example.com", 443, "AKIA2", true))
            .unwrap();
        assert_eq!(repo.load_all().len(), 2, "アクセスキーが違えば別接続");

        assert_ne!(
            endpoint_profile("s3.example.com", 443, "AKIA1", true).credential_key(),
            endpoint_profile("s3.example.com", 443, "AKIA2", true).credential_key(),
        );
    }

    /// `s3://`（HTTPS）と `s3http://`（平文）は別エンドポイント＝資格情報を取り違えない。
    #[test]
    fn test_secure_and_plain_have_distinct_credential_keys() {
        let plain = endpoint_profile("host", 443, "AKIA1", false);
        let secure = endpoint_profile("host", 443, "AKIA1", true);
        assert_eq!(plain.credential_key(), "s3http_host_p443_AKIA1");
        assert_eq!(secure.credential_key(), "s3_host_p443_AKIA1");
        assert_ne!(plain.credential_key(), secure.credential_key());
    }
}
