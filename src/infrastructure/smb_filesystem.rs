pub mod connection;

use crate::domain::error::AppError;
use std::path::Path;

/// 永続化される SMB 接続設定（パスワードは DPAPI で別途暗号化して保存）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SmbConnectionConfig {
    pub server: String,
    pub share: String,
    pub display_name: Option<String>,
    pub username: Option<String>,
    pub domain: Option<String>,
}

/// SMB接続に使用する資格情報。
/// メモリ上にのみ保持し、永続化は #135 で実装する。
#[derive(Debug, Clone)]
pub struct SmbCredential {
    pub username: String,
    pub domain: Option<String>,
    pub password: String,
}

/// SMB共有への接続ライフサイクルを管理する。
/// ファイル操作自体は既存の `LocalFileSystem` に委譲し、
/// このマネージャーは接続確立・切断・状態確認のみを担当する。
pub struct SmbConnectionManager;

impl SmbConnectionManager {
    /// UNCパス（`\\server\share`）への接続を確立する。
    /// `credential` が `None` の場合は匿名接続を試みる。
    pub fn connect(
        server: &str,
        share: &str,
        credential: Option<&SmbCredential>,
    ) -> Result<(), AppError> {
        let unc_path = format!(r"\\{}\{}", server, share);
        let (username, password, domain) = match credential {
            Some(c) => (
                Some(c.username.as_str()),
                Some(c.password.as_str()),
                c.domain.as_deref(),
            ),
            None => (None, None, None),
        };
        connection::connect_share(&unc_path, username, password, domain)
    }

    /// UNCパスへの接続を切断する。
    pub fn disconnect(server: &str, share: &str) -> Result<(), AppError> {
        let unc_path = format!(r"\\{}\{}", server, share);
        connection::disconnect_share(&unc_path)
    }

    /// 指定したサーバー・共有名への接続が確立済みかを返す。
    pub fn is_connected(server: &str, share: &str) -> bool {
        let unc_path = format!(r"\\{}\{}", server, share);
        connection::is_share_connected(&unc_path)
    }

    /// ERROR_NETNAME_DELETED (セッション切断) 発生時に1回だけ自動再接続を試みる。
    /// 再接続成功時は `Ok(true)`、資格情報なし時は `Ok(false)`、再接続失敗時は `Err`。
    pub fn try_reconnect(server: &str, share: &str) -> Result<bool, AppError> {
        let unc_path = format!(r"\\{}\{}", server, share);
        connection::try_reconnect_share(&unc_path)
    }

    /// パスが UNCパスであれば `(server, share)` を返す。
    pub fn parse_unc(path: &Path) -> Option<(String, String)> {
        use std::path::Component;
        for component in path.components() {
            if let Component::Prefix(prefix) = component
                && let std::path::Prefix::UNC(server, share) = prefix.kind()
            {
                return Some((
                    server.to_string_lossy().to_string(),
                    share.to_string_lossy().to_string(),
                ));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_smb_credentials_serialization() {
        let config = SmbConnectionConfig {
            server: "my-server".to_string(),
            share: "shared".to_string(),
            display_name: Some("My Share".to_string()),
            username: Some("user1".to_string()),
            domain: Some("DOMAIN".to_string()),
        };
        let json = serde_json::to_string(&config).unwrap();
        let restored: SmbConnectionConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.server, config.server);
        assert_eq!(restored.share, config.share);
        assert_eq!(restored.display_name, config.display_name);
        assert_eq!(restored.username, config.username);
        assert_eq!(restored.domain, config.domain);
    }

    #[test]
    fn test_smb_credentials_serialization_optional_fields_none() {
        let config = SmbConnectionConfig {
            server: "server".to_string(),
            share: "share".to_string(),
            display_name: None,
            username: None,
            domain: None,
        };
        let json = serde_json::to_string(&config).unwrap();
        let restored: SmbConnectionConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.server, config.server);
        assert_eq!(restored.share, config.share);
        assert!(restored.display_name.is_none());
        assert!(restored.username.is_none());
        assert!(restored.domain.is_none());
    }

    #[test]
    fn test_parse_unc_valid() {
        let path = Path::new(r"\\server\share\subdir");
        let result = SmbConnectionManager::parse_unc(path);
        assert_eq!(result, Some(("server".to_string(), "share".to_string())));
    }

    #[test]
    fn test_parse_unc_root() {
        let path = Path::new(r"\\server\share");
        let result = SmbConnectionManager::parse_unc(path);
        assert_eq!(result, Some(("server".to_string(), "share".to_string())));
    }

    #[test]
    fn test_parse_unc_invalid() {
        let path = Path::new(r"C:\Users");
        let result = SmbConnectionManager::parse_unc(path);
        assert_eq!(result, None);
    }

    #[test]
    fn test_is_connected_default_false() {
        let result = SmbConnectionManager::is_connected("nonexistent-server", "nonexistent-share");
        assert!(!result);
    }
}
