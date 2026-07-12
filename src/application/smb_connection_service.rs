use crate::domain::error::AppError;
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use crate::infrastructure::smb_filesystem::{
    SmbConnectionConfig, SmbConnectionManager, SmbCredential,
};

/// SMB 接続ダイアログの結果。presentation 層のダイアログが入力を収集して本型を組み立て、
/// `SmbConnectionService` へ渡す（application 層は presentation に依存しないため定義をこちらに置く）。
pub struct SmbConnectResult {
    pub server: String,
    pub share: String,
    pub credential: Option<SmbCredential>,
    pub save_credentials: bool,
}

// ── 依存性注入用 trait ────────────────────────────────────────────────────────

pub(crate) trait SmbStore {
    fn load_all(&self) -> Vec<SmbConnectionConfig>;
    fn save_all(&self, configs: &[SmbConnectionConfig]) -> Result<(), AppError>;
    fn save_password(&self, server: &str, share: &str, password: &str) -> Result<(), AppError>;
    fn load_password(&self, server: &str, share: &str) -> Option<String>;
    fn delete_password(&self, server: &str, share: &str) -> Result<(), AppError>;
}

pub(crate) trait SmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&SmbCredential>,
    ) -> Result<(), AppError>;
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError>;
}

// ── 本番実装 ──────────────────────────────────────────────────────────────────

#[derive(Default)]
struct RealSmbStore {
    repo: SmbConnectionRepository,
}

impl SmbStore for RealSmbStore {
    fn load_all(&self) -> Vec<SmbConnectionConfig> {
        self.repo.load_all()
    }
    fn save_all(&self, configs: &[SmbConnectionConfig]) -> Result<(), AppError> {
        self.repo.save_all(configs)
    }
    fn save_password(&self, server: &str, share: &str, password: &str) -> Result<(), AppError> {
        self.repo.save_password(server, share, password)
    }
    fn load_password(&self, server: &str, share: &str) -> Option<String> {
        self.repo.load_password(server, share)
    }
    fn delete_password(&self, server: &str, share: &str) -> Result<(), AppError> {
        self.repo.delete_password(server, share)
    }
}

struct RealSmbDriver;

impl SmbDriver for RealSmbDriver {
    fn connect(
        &self,
        server: &str,
        share: &str,
        credential: Option<&SmbCredential>,
    ) -> Result<(), AppError> {
        SmbConnectionManager::connect(server, share, credential)
    }
    fn disconnect(&self, server: &str, share: &str) -> Result<(), AppError> {
        SmbConnectionManager::disconnect(server, share)
    }
}

// ── ユースケース ──────────────────────────────────────────────────────────────

/// 接続済み SMB 共有の管理ユースケース。
pub struct SmbConnectionService;

impl SmbConnectionService {
    /// 接続成功後に設定を永続化する。
    /// `save_credentials` が true の場合のみパスワードも DPAPI で保存する。
    pub fn add(result: &SmbConnectResult) -> Result<(), AppError> {
        Self::add_impl(&RealSmbStore::default(), result)
    }

    /// 接続を切断し、設定とパスワードを削除する。
    pub fn remove(server: &str, share: &str) -> Result<(), AppError> {
        Self::remove_impl(&RealSmbStore::default(), &RealSmbDriver, server, share)
    }

    /// 保存済み認証情報を使って再接続を試みる。
    /// 認証情報が保存されていない場合は匿名接続を試みる。
    pub fn reconnect(server: &str, share: &str) -> Result<(), AppError> {
        Self::reconnect_impl(&RealSmbStore::default(), &RealSmbDriver, server, share)
    }

    /// 保存済み接続設定の一覧を返す。
    pub fn list() -> Vec<SmbConnectionConfig> {
        SmbConnectionRepository::new().load_all()
    }

    /// 指定した共有への接続が確立済みかを返す。
    pub fn is_connected(server: &str, share: &str) -> bool {
        SmbConnectionManager::is_connected(server, share)
    }

    // ── 内部実装（テスト可能） ────────────────────────────────────────────────

    pub(crate) fn add_impl(
        store: &dyn SmbStore,
        result: &SmbConnectResult,
    ) -> Result<(), AppError> {
        let mut configs = store.load_all();

        // 同一サーバー・共有の重複エントリを上書き
        configs.retain(|c| !(c.server == result.server && c.share == result.share));

        let (username, domain) = match &result.credential {
            Some(c) => (Some(c.username.clone()), c.domain.clone()),
            None => (None, None),
        };

        configs.push(SmbConnectionConfig {
            server: result.server.clone(),
            share: result.share.clone(),
            display_name: None,
            username,
            domain,
        });

        store.save_all(&configs)?;

        if result.save_credentials
            && let Some(cred) = &result.credential
        {
            store.save_password(&result.server, &result.share, &cred.password)?;
        }

        Ok(())
    }

    pub(crate) fn remove_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        // 切断（失敗しても設定は削除する）
        if let Err(e) = driver.disconnect(server, share) {
            log::warn!("SMB disconnect failed for \\\\{}\\{}: {}", server, share, e);
        }

        let mut configs = store.load_all();
        configs.retain(|c| !(c.server == server && c.share == share));
        store.save_all(&configs)?;
        store.delete_password(server, share)?;

        Ok(())
    }

    pub(crate) fn reconnect_impl(
        store: &dyn SmbStore,
        driver: &dyn SmbDriver,
        server: &str,
        share: &str,
    ) -> Result<(), AppError> {
        let configs = store.load_all();
        let config = configs
            .iter()
            .find(|c| c.server == server && c.share == share);

        let credential = match config {
            Some(cfg) if cfg.username.is_some() => {
                let password = store.load_password(server, share).unwrap_or_default();
                Some(SmbCredential {
                    username: cfg.username.clone().unwrap_or_default(),
                    domain: cfg.domain.clone(),
                    password,
                })
            }
            _ => None,
        };

        driver.connect(server, share, credential.as_ref())
    }
}

// ── ユニットテスト ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    // ── モック実装 ────────────────────────────────────────────────────────────

    #[derive(Default)]
    struct MockSmbStore {
        configs: RefCell<Vec<SmbConnectionConfig>>,
        passwords: RefCell<HashMap<String, String>>,
    }

    impl MockSmbStore {
        fn password_key(server: &str, share: &str) -> String {
            format!("{}/{}", server, share)
        }
    }

    impl SmbStore for MockSmbStore {
        fn load_all(&self) -> Vec<SmbConnectionConfig> {
            self.configs.borrow().clone()
        }
        fn save_all(&self, configs: &[SmbConnectionConfig]) -> Result<(), AppError> {
            *self.configs.borrow_mut() = configs.to_vec();
            Ok(())
        }
        fn save_password(&self, server: &str, share: &str, password: &str) -> Result<(), AppError> {
            self.passwords
                .borrow_mut()
                .insert(Self::password_key(server, share), password.to_string());
            Ok(())
        }
        fn load_password(&self, server: &str, share: &str) -> Option<String> {
            self.passwords
                .borrow()
                .get(&Self::password_key(server, share))
                .cloned()
        }
        fn delete_password(&self, server: &str, share: &str) -> Result<(), AppError> {
            self.passwords
                .borrow_mut()
                .remove(&Self::password_key(server, share));
            Ok(())
        }
    }

    struct MockSmbDriver {
        /// connect() が返す結果（None = Ok(())）
        connect_result: Option<String>,
        /// disconnect() が返す結果（None = Ok(())）
        disconnect_result: Option<String>,
        connect_calls: RefCell<Vec<(String, String)>>,
        /// connect() に渡された credential の (username, password) を記録する
        last_credential: RefCell<Option<(String, String)>>,
    }

    impl MockSmbDriver {
        fn succeeds() -> Self {
            Self {
                connect_result: None,
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
            }
        }

        fn connect_fails(msg: &str) -> Self {
            Self {
                connect_result: Some(msg.to_string()),
                disconnect_result: None,
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
            }
        }

        fn disconnect_fails(msg: &str) -> Self {
            Self {
                connect_result: None,
                disconnect_result: Some(msg.to_string()),
                connect_calls: RefCell::new(vec![]),
                last_credential: RefCell::new(None),
            }
        }
    }

    impl SmbDriver for MockSmbDriver {
        fn connect(
            &self,
            server: &str,
            share: &str,
            credential: Option<&SmbCredential>,
        ) -> Result<(), AppError> {
            self.connect_calls
                .borrow_mut()
                .push((server.to_string(), share.to_string()));
            *self.last_credential.borrow_mut() =
                credential.map(|c| (c.username.clone(), c.password.clone()));
            match &self.connect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
        fn disconnect(&self, _server: &str, _share: &str) -> Result<(), AppError> {
            match &self.disconnect_result {
                Some(e) => Err(AppError::SmbConnectionError {
                    message: e.to_string(),
                    win32_code: None,
                }),
                None => Ok(()),
            }
        }
    }

    fn make_connect_result(server: &str, share: &str) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: None,
            save_credentials: false,
        }
    }

    fn make_connect_result_with_creds(
        server: &str,
        share: &str,
        username: &str,
        password: &str,
    ) -> SmbConnectResult {
        SmbConnectResult {
            server: server.to_string(),
            share: share.to_string(),
            credential: Some(SmbCredential {
                username: username.to_string(),
                domain: None,
                password: password.to_string(),
            }),
            save_credentials: true,
        }
    }

    // ── テストケース ──────────────────────────────────────────────────────────

    /// add(): 新規接続の追加と永続化が成功するケース
    #[test]
    fn add_new_connection_is_persisted() {
        let store = MockSmbStore::default();
        let result = make_connect_result("myserver", "docs");

        SmbConnectionService::add_impl(&store, &result).unwrap();

        let configs = store.load_all();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].server, "myserver");
        assert_eq!(configs[0].share, "docs");
        assert!(configs[0].username.is_none());
    }

    /// add(): 同一ホスト名で重複登録したとき既存エントリが上書きされるケース
    #[test]
    fn add_duplicate_server_share_overwrites_existing() {
        let store = MockSmbStore::default();
        let first = make_connect_result_with_creds("srv", "data", "alice", "pass1");
        SmbConnectionService::add_impl(&store, &first).unwrap();

        let second = make_connect_result_with_creds("srv", "data", "bob", "pass2");
        SmbConnectionService::add_impl(&store, &second).unwrap();

        let configs = store.load_all();
        assert_eq!(configs.len(), 1, "重複エントリは1件に上書きされるべき");
        assert_eq!(configs[0].username.as_deref(), Some("bob"));
        assert_eq!(store.load_password("srv", "data").as_deref(), Some("pass2"));
    }

    /// remove(): 存在しない接続を削除しようとしたとき、エラーにならず設定も変化しないケース
    #[test]
    fn remove_nonexistent_connection_is_noop() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::disconnect_fails("no connection");

        // 事前に別のエントリを1件追加
        store
            .save_all(&[SmbConnectionConfig {
                server: "other".to_string(),
                share: "share".to_string(),
                display_name: None,
                username: None,
                domain: None,
            }])
            .unwrap();

        // 存在しないエントリの削除はエラーにならない
        SmbConnectionService::remove_impl(&store, &driver, "ghost", "void").unwrap();

        // 既存エントリは保持されている
        assert_eq!(store.load_all().len(), 1);
    }

    /// reconnect(): 認証情報が正しい場合の再接続成功
    #[test]
    fn reconnect_with_saved_credentials_succeeds() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::succeeds();

        store
            .save_all(&[SmbConnectionConfig {
                server: "fileserver".to_string(),
                share: "projects".to_string(),
                display_name: None,
                username: Some("user1".to_string()),
                domain: None,
            }])
            .unwrap();
        store
            .save_password("fileserver", "projects", "secret")
            .unwrap();

        SmbConnectionService::reconnect_impl(&store, &driver, "fileserver", "projects").unwrap();

        let calls = driver.connect_calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], ("fileserver".to_string(), "projects".to_string()));

        // 保存済みの username / password が実際に渡されたことを検証する
        let cred = driver.last_credential.borrow();
        let (username, password) = cred.as_ref().expect("credential が渡されていない");
        assert_eq!(username, "user1");
        assert_eq!(password, "secret");
    }

    /// reconnect(): 接続失敗時にエラーが返却される
    #[test]
    fn reconnect_propagates_connect_error() {
        let store = MockSmbStore::default();
        let driver = MockSmbDriver::connect_fails("unreachable");

        store
            .save_all(&[SmbConnectionConfig {
                server: "badserver".to_string(),
                share: "data".to_string(),
                display_name: None,
                username: None,
                domain: None,
            }])
            .unwrap();

        let result = SmbConnectionService::reconnect_impl(&store, &driver, "badserver", "data");

        assert!(result.is_err(), "接続失敗時はエラーを返すべき");
        // 設定は変化しない
        assert_eq!(store.load_all().len(), 1);
    }
}
