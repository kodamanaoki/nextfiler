use crate::domain::error::AppError;
use crate::infrastructure::smb_filesystem::SmbConnectionConfig;
use std::path::PathBuf;
use std::sync::Arc;

/// 接続設定メタデータの保存先（パスワードを除く）。
fn default_connections_path() -> PathBuf {
    let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("nextfiler");
    path.push("smb_connections.json");
    path
}

/// DPAPI パスワードファイルのキー名。
fn password_key(server: &str, share: &str) -> String {
    // ファイル名に使えない文字を排除するため英数字以外はアンダースコアに置換
    let sanitize = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("smb_{}_{}", sanitize(server), sanitize(share))
}

// ── PasswordStorage trait ─────────────────────────────────────────────────────

pub(crate) trait PasswordStorage: Send + Sync {
    fn save_password(&self, key: &str, password: &str) -> Result<(), AppError>;
    fn load_password(&self, key: &str) -> Result<Option<String>, AppError>;
    fn delete_password(&self, key: &str) -> Result<(), AppError>;
}

// ── 本番実装: DPAPI ───────────────────────────────────────────────────────────

pub(crate) struct DpapiPasswordStorage;

impl PasswordStorage for DpapiPasswordStorage {
    fn save_password(&self, key: &str, password: &str) -> Result<(), AppError> {
        use crate::domain::auth::{AuthToken, TokenStorage};
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let storage = DpapiTokenStorage::with_key(key);
        let token = AuthToken {
            access_token: password.to_string(),
            refresh_token: None,
            expires_at: None,
            user_display_name: None,
            user_email: None,
            organization_name: None,
        };
        storage.save(&token)
    }

    fn load_password(&self, key: &str) -> Result<Option<String>, AppError> {
        use crate::domain::auth::TokenStorage;
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let storage = DpapiTokenStorage::with_key(key);
        Ok(storage.load()?.map(|t| t.access_token))
    }

    fn delete_password(&self, key: &str) -> Result<(), AppError> {
        use crate::domain::auth::TokenStorage;
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let storage = DpapiTokenStorage::with_key(key);
        storage.clear()
    }
}

// ── リポジトリ ────────────────────────────────────────────────────────────────

/// 接続設定の永続化を担当するリポジトリ。
pub struct SmbConnectionRepository {
    connections_path: PathBuf,
    password_storage: Arc<dyn PasswordStorage>,
}

impl Default for SmbConnectionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl SmbConnectionRepository {
    pub fn new() -> Self {
        Self {
            connections_path: default_connections_path(),
            password_storage: Arc::new(DpapiPasswordStorage),
        }
    }

    /// テスト用: 任意のパスを注入する。
    #[cfg(test)]
    pub fn with_path(path: PathBuf) -> Self {
        Self {
            connections_path: path,
            password_storage: Arc::new(DpapiPasswordStorage),
        }
    }

    /// テスト用: パスとパスワードストレージを注入する。
    #[cfg(test)]
    pub(crate) fn with_path_and_storage(path: PathBuf, storage: Arc<dyn PasswordStorage>) -> Self {
        Self {
            connections_path: path,
            password_storage: storage,
        }
    }

    /// 保存済み接続設定の一覧を返す。ファイルが存在しない場合は空リストを返す。
    pub fn load_all(&self) -> Vec<SmbConnectionConfig> {
        if !self.connections_path.exists() {
            return Vec::new();
        }
        match std::fs::read_to_string(&self.connections_path) {
            Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
            Err(e) => {
                log::warn!("Failed to read smb_connections.json: {}", e);
                Vec::new()
            }
        }
    }

    /// 接続設定の一覧を上書き保存する。
    pub fn save_all(&self, configs: &[SmbConnectionConfig]) -> Result<(), AppError> {
        if let Some(parent) = self.connections_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
        }
        let json = serde_json::to_string_pretty(configs)
            .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
        std::fs::write(&self.connections_path, json)
            .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))
    }

    /// パスワードを DPAPI で暗号化して保存する。
    pub fn save_password(&self, server: &str, share: &str, password: &str) -> Result<(), AppError> {
        let key = password_key(server, share);
        self.password_storage.save_password(&key, password)
    }

    /// 保存済みパスワードを復号して返す。
    pub fn load_password(&self, server: &str, share: &str) -> Option<String> {
        let key = password_key(server, share);
        match self.password_storage.load_password(&key) {
            Ok(result) => result,
            Err(e) => {
                log::warn!(
                    "Failed to load SMB password for \\\\{}\\{}: {}",
                    server,
                    share,
                    e
                );
                None
            }
        }
    }

    /// 保存済みパスワードを削除する。
    pub fn delete_password(&self, server: &str, share: &str) -> Result<(), AppError> {
        let key = password_key(server, share);
        self.password_storage.delete_password(&key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::smb_filesystem::SmbConnectionConfig;
    use std::collections::HashMap;
    use std::sync::Mutex;

    // ── MockPasswordStorage ───────────────────────────────────────────────────

    #[derive(Default)]
    struct MockPasswordStorage(Mutex<HashMap<String, String>>);

    impl PasswordStorage for MockPasswordStorage {
        fn save_password(&self, key: &str, password: &str) -> Result<(), AppError> {
            self.0
                .lock()
                .unwrap()
                .insert(key.to_string(), password.to_string());
            Ok(())
        }

        fn load_password(&self, key: &str) -> Result<Option<String>, AppError> {
            Ok(self.0.lock().unwrap().get(key).cloned())
        }

        fn delete_password(&self, key: &str) -> Result<(), AppError> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
    }

    fn make_config(server: &str, share: &str) -> SmbConnectionConfig {
        SmbConnectionConfig {
            server: server.to_string(),
            share: share.to_string(),
            display_name: None,
            username: Some("user".to_string()),
            domain: None,
        }
    }

    fn make_repo_with_mock(
        dir: &tempfile::TempDir,
    ) -> (SmbConnectionRepository, Arc<MockPasswordStorage>) {
        let mock = Arc::new(MockPasswordStorage::default());
        let repo = SmbConnectionRepository::with_path_and_storage(
            dir.path().join("smb_connections.json"),
            Arc::clone(&mock) as Arc<dyn PasswordStorage>,
        );
        (repo, mock)
    }

    // ── password_key ──────────────────────────────────────────────────────────

    #[test]
    fn test_password_key_sanitizes_special_chars() {
        let key = password_key("my-server.local", "share name");
        assert_eq!(key, "smb_my-server_local_share_name");
    }

    #[test]
    fn test_password_key_alphanumeric_unchanged() {
        let key = password_key("server1", "share1");
        assert_eq!(key, "smb_server1_share1");
    }

    #[test]
    fn test_password_key_slash_in_server_name() {
        let key = password_key("corp/dept/server", "files");
        assert_eq!(key, "smb_corp_dept_server_files");
    }

    // ── load_all / save_all ───────────────────────────────────────────────────

    #[test]
    fn test_load_all_nonexistent_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_path(dir.path().join("smb_connections.json"));

        assert!(repo.load_all().is_empty());
    }

    #[test]
    fn test_save_and_load_all_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_path(dir.path().join("smb_connections.json"));

        let configs = vec![
            make_config("server1", "docs"),
            make_config("server2", "data"),
        ];
        repo.save_all(&configs).unwrap();

        let loaded = repo.load_all();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].server, "server1");
        assert_eq!(loaded[0].share, "docs");
        assert_eq!(loaded[1].server, "server2");
        assert_eq!(loaded[1].share, "data");
    }

    #[test]
    fn test_load_all_corrupt_json_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb_connections.json");
        std::fs::write(&path, b"{invalid json!!!").unwrap();

        let repo = SmbConnectionRepository::with_path(path);
        assert!(repo.load_all().is_empty());
    }

    #[test]
    fn test_load_all_incomplete_json_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("smb_connections.json");
        std::fs::write(&path, b"[{\"server\": \"x\"").unwrap(); // 不完全な JSON

        let repo = SmbConnectionRepository::with_path(path);
        assert!(repo.load_all().is_empty());
    }

    #[test]
    fn test_save_all_creates_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        // 存在しないサブディレクトリのパスを指定する
        let path = dir
            .path()
            .join("subdir")
            .join("nested")
            .join("smb_connections.json");
        let repo = SmbConnectionRepository::with_path(path.clone());

        repo.save_all(&[make_config("srv", "share")]).unwrap();

        assert!(path.exists(), "save_all はディレクトリを自動作成するべき");
    }

    #[test]
    fn test_save_all_empty_list_then_load_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let repo = SmbConnectionRepository::with_path(dir.path().join("smb_connections.json"));

        repo.save_all(&[]).unwrap();
        assert!(repo.load_all().is_empty());
    }

    // ── save_password / load_password (MockPasswordStorage) ──────────────────

    #[test]
    fn test_save_and_load_password_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _mock) = make_repo_with_mock(&dir);

        repo.save_password("srv", "share", "s3cr3t!").unwrap();
        let loaded = repo.load_password("srv", "share");
        repo.delete_password("srv", "share").unwrap();

        assert_eq!(loaded.as_deref(), Some("s3cr3t!"));
    }

    #[test]
    fn test_save_password_twice_load_returns_latest() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _mock) = make_repo_with_mock(&dir);

        repo.save_password("srv", "share", "first_pass").unwrap();
        repo.save_password("srv", "share", "second_pass").unwrap();
        let loaded = repo.load_password("srv", "share");
        repo.delete_password("srv", "share").unwrap();

        assert_eq!(loaded.as_deref(), Some("second_pass"));
    }

    #[test]
    fn test_load_password_nonexistent_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _mock) = make_repo_with_mock(&dir);

        let result = repo.load_password("never_saved_server", "share");
        assert!(result.is_none());
    }

    #[test]
    fn test_delete_password_removes_entry() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, _mock) = make_repo_with_mock(&dir);

        repo.save_password("srv", "share", "pass").unwrap();
        repo.delete_password("srv", "share").unwrap();
        assert!(repo.load_password("srv", "share").is_none());
    }

    // ── DPAPI 実 roundtrip（Windows 対話セッションが必要） ───────────────────

    #[test]
    #[ignore = "Requires Windows DPAPI access for the current interactive user"]
    fn test_save_and_load_password_roundtrip_with_real_dpapi() {
        let repo = SmbConnectionRepository::new();
        let server = "test_dpapi_srv_roundtrip";
        let share = "test_share";
        let password = "s3cr3t!";

        repo.save_password(server, share, password).unwrap();
        let loaded = repo.load_password(server, share);
        repo.delete_password(server, share).unwrap();

        assert_eq!(loaded.as_deref(), Some(password));
    }
}
