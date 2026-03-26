use crate::domain::error::AppError;
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use crate::infrastructure::smb_filesystem::{
    SmbConnectionConfig, SmbConnectionManager, SmbCredential,
};
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectResult;

/// 接続済み SMB 共有の管理ユースケース。
pub struct SmbConnectionService;

impl SmbConnectionService {
    /// 接続成功後に設定を永続化する。
    /// `save_credentials` が true の場合のみパスワードも DPAPI で保存する。
    pub fn add(result: &SmbConnectResult) -> Result<(), AppError> {
        let mut configs = SmbConnectionRepository::load_all();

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

        SmbConnectionRepository::save_all(&configs)?;

        if result.save_credentials
            && let Some(cred) = &result.credential
        {
            SmbConnectionRepository::save_password(&result.server, &result.share, &cred.password)?;
        }

        Ok(())
    }

    /// 接続を切断し、設定とパスワードを削除する。
    pub fn remove(server: &str, share: &str) -> Result<(), AppError> {
        // 切断（失敗しても設定は削除する）
        if let Err(e) = SmbConnectionManager::disconnect(server, share) {
            log::warn!("SMB disconnect failed for \\\\{}\\{}: {}", server, share, e);
        }

        let mut configs = SmbConnectionRepository::load_all();
        configs.retain(|c| !(c.server == server && c.share == share));
        SmbConnectionRepository::save_all(&configs)?;
        SmbConnectionRepository::delete_password(server, share)?;

        Ok(())
    }

    /// 保存済み認証情報を使って再接続を試みる。
    /// 認証情報が保存されていない場合は匿名接続を試みる。
    pub fn reconnect(server: &str, share: &str) -> Result<(), AppError> {
        let configs = SmbConnectionRepository::load_all();
        let config = configs
            .iter()
            .find(|c| c.server == server && c.share == share);

        let credential = match config {
            Some(cfg) if cfg.username.is_some() => {
                let password =
                    SmbConnectionRepository::load_password(server, share).unwrap_or_default();
                Some(SmbCredential {
                    username: cfg.username.clone().unwrap_or_default(),
                    domain: cfg.domain.clone(),
                    password,
                })
            }
            _ => None,
        };

        SmbConnectionManager::connect(server, share, credential.as_ref())
    }

    /// 保存済み接続設定の一覧を返す。
    pub fn list() -> Vec<SmbConnectionConfig> {
        SmbConnectionRepository::load_all()
    }

    /// 指定した共有への接続が確立済みかを返す。
    pub fn is_connected(server: &str, share: &str) -> bool {
        SmbConnectionManager::is_connected(server, share)
    }
}
