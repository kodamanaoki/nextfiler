use crate::domain::connection_profile::{ConnectionProfile, ConnectionProfileStore};
use crate::domain::error::AppError;
use crate::infrastructure::json_file::{
    JsonReadFailure, guard_overwrite, read_json, write_json_atomically,
};
use std::path::PathBuf;

/// [`ConnectionProfile`] の一覧を平文 JSON で保存する汎用ストア。
///
/// 秘匿部を含まない（パスワード等は [`super::DpapiCredentialStore`] が別途暗号化保存する）ため
/// 平文でよい。スキーム毎に `<data_dir>/nextfiler/connections/<scheme>.json` へ保存する。
pub struct JsonConnectionProfileStore {
    file_path: PathBuf,
}

impl JsonConnectionProfileStore {
    /// スキーム名に対応する `<data_dir>/nextfiler/connections/<scheme>.json` を保存先とする。
    pub fn for_scheme(scheme: &str) -> Self {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("nextfiler");
        path.push("connections");
        path.push(format!("{}.json", scheme));
        Self { file_path: path }
    }

    /// 保存先ファイルが存在するかを返す（移行の要否判定に使う）。
    pub fn exists(&self) -> bool {
        self.file_path.exists()
    }

    /// テスト用: 任意のファイルパスを注入する。
    #[cfg(test)]
    pub fn with_path(path: PathBuf) -> Self {
        Self { file_path: path }
    }
}

impl ConnectionProfileStore for JsonConnectionProfileStore {
    fn load_all(&self) -> Vec<ConnectionProfile> {
        match read_json::<Vec<ConnectionProfile>>(&self.file_path) {
            Ok(Some(profiles)) => profiles,
            Ok(None) => Vec::new(),
            Err(JsonReadFailure::Read(e)) => {
                log::warn!(
                    "Failed to read connection profiles {:?}: {}",
                    self.file_path,
                    e
                );
                Vec::new()
            }
            Err(JsonReadFailure::Parse(e)) => {
                log::warn!(
                    "Failed to parse connection profiles {:?}: {}",
                    self.file_path,
                    e
                );
                Vec::new()
            }
        }
    }

    /// 書く直前に毎回、現在のファイルを確かめる（このストアはキャッシュを持たず毎回読むため、
    /// 起動時の判断を持ち越さない。tab_set_repository と同じ理由）。壊れていれば `.invalid` へ
    /// 退避してから書き、退避できなければ原本に触れず失敗にする（#2875）。
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError> {
        guard_overwrite::<Vec<ConnectionProfile>>(&self.file_path, "connection profiles")?;
        write_json_atomically(&self.file_path, profiles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::credential::CredentialKind;

    fn profile(scheme: &str, host: &str, share: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: scheme.to_string(),
            host: host.to_string(),
            port: None,
            path: Some(share.to_string()),
            username: Some("user".to_string()),
            domain: None,
            display_name: None,
            credential_kind: Some(CredentialKind::UsernamePassword),
        }
    }

    #[test]
    fn test_for_scheme_builds_path() {
        let store = JsonConnectionProfileStore::for_scheme("smb");
        assert!(
            store.file_path.ends_with("connections/smb.json")
                || store.file_path.ends_with("connections\\smb.json")
        );
    }

    #[test]
    fn test_load_all_nonexistent_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));
        assert!(store.load_all().is_empty());
        assert!(!store.exists());
    }

    #[test]
    fn test_save_and_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));

        let profiles = vec![
            profile("smb", "server1", "docs"),
            profile("smb", "server2", "data"),
        ];
        store.save_all(&profiles).unwrap();

        assert!(store.exists());
        let loaded = store.load_all();
        assert_eq!(loaded, profiles);
    }

    #[test]
    fn test_save_all_creates_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join("nested")
            .join("connections")
            .join("smb.json");
        let store = JsonConnectionProfileStore::with_path(path.clone());

        store.save_all(&[profile("smb", "srv", "share")]).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_load_all_corrupt_json_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();

        let store = JsonConnectionProfileStore::with_path(path);
        assert!(store.load_all().is_empty());
    }

    #[test]
    fn test_save_empty_then_load_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonConnectionProfileStore::with_path(dir.path().join("smb.json"));
        store.save_all(&[]).unwrap();
        assert!(store.load_all().is_empty());
    }

    #[test]
    fn save_all_preserves_corrupt_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();

        let store = JsonConnectionProfileStore::with_path(path);
        store.save_all(&[profile("smb", "srv", "share")]).unwrap();

        let backup = dir.path().join("smb.json.invalid");
        assert_eq!(std::fs::read(&backup).unwrap(), b"{not valid json");
        assert_eq!(store.load_all().len(), 1);
    }

    #[test]
    fn save_all_refuses_when_original_cannot_be_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb.json");
        std::fs::write(&path, b"{not valid json").unwrap();
        // 同名ディレクトリで退避（copy）を失敗させる。
        std::fs::create_dir(dir.path().join("smb.json.invalid")).unwrap();

        let store = JsonConnectionProfileStore::with_path(path.clone());
        assert!(store.save_all(&[profile("smb", "srv", "share")]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not valid json");
    }
}
