//! FTP / FTPS 接続情報の永続化（#871）。
//!
//! 接続メタデータ（非秘匿）は汎用 [`JsonConnectionProfileStore`]（`connections/ftp.json`）へ、
//! 資格情報（パスワード）は汎用 [`DpapiCredentialStore`]（`<credential_key>.dat`）へ DPAPI 暗号化
//! して委譲する。`ftp://` と `ftps://` の両プロファイルは 1 つの JSON に同居し、各要素の
//! `scheme`（`"ftp"` / `"ftps"`）と `credential_key`（scheme を含む）で区別する。SFTP のリポジトリ
//! と同型（known_hosts の代わりに証明書 TOFU は [`crate::infrastructure::cert_tofu`] が別途担う）。

use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::credential::{Credential, CredentialStore};
use crate::domain::error::AppError;
use crate::infrastructure::credential::{DpapiCredentialStore, JsonConnectionProfileStore};

/// FTP プロファイル JSON のスキーム名（保存ファイル名 `connections/ftp.json` の基）。
/// 個々のプロファイルの `scheme` は `"ftp"` / `"ftps"` で、本定数はストアの束ね名。
pub(crate) const FTP_STORE_SCHEME: &str = "ftp";

/// FTP / FTPS 接続情報の永続化リポジトリ。プロファイル（JSON 平文）と資格情報（DPAPI 暗号化）を扱う。
pub struct FtpConnectionRepository {
    profile_store: JsonConnectionProfileStore,
}

impl Default for FtpConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl FtpConnectionRepository {
    /// 既定の保存先（`<data_dir>/nextfiler/connections/ftp.json` と DPAPI 既定パス）を使う。
    pub fn new() -> Self {
        Self {
            profile_store: JsonConnectionProfileStore::for_scheme(FTP_STORE_SCHEME),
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
                    "Failed to load FTP credential for {}: {}",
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

        // 同一エンドポイント（scheme/host/port/path）は上書き。
        repo.upsert_profile(&profile("host", 21, "bob", false))
            .unwrap();
        let all = repo.load_all();
        assert_eq!(all.len(), 1, "同一接続先は 1 件に上書き");
        assert_eq!(all[0].username.as_deref(), Some("bob"));

        // ftps は別スキーム＝別エンドポイント。
        repo.upsert_profile(&profile("host", 21, "carol", true))
            .unwrap();
        assert_eq!(repo.load_all().len(), 2, "ftp と ftps は別接続先");
    }

    #[test]
    fn test_ftp_and_ftps_have_distinct_credential_keys() {
        // 同一 host/port でも ftp と ftps は別 credential_key（資格情報を取り違えない）。
        let plain = profile("host", 21, "u", false);
        let secure = profile("host", 21, "u", true);
        assert_eq!(plain.credential_key(), "ftp_host_p21");
        assert_eq!(secure.credential_key(), "ftps_host_p21");
        assert_ne!(plain.credential_key(), secure.credential_key());
    }
}
