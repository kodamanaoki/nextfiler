use crate::domain::error::AppError;
use crate::infrastructure::smb_filesystem::SmbConnectionConfig;
use std::path::PathBuf;

/// 接続設定メタデータの保存先（パスワードを除く）。
fn connections_file_path() -> PathBuf {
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

/// 接続設定の永続化を担当するリポジトリ。
pub struct SmbConnectionRepository;

impl SmbConnectionRepository {
    /// 保存済み接続設定の一覧を返す。ファイルが存在しない場合は空リストを返す。
    pub fn load_all() -> Vec<SmbConnectionConfig> {
        let path = connections_file_path();
        if !path.exists() {
            return Vec::new();
        }
        match std::fs::read_to_string(&path) {
            Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
            Err(e) => {
                log::warn!("Failed to read smb_connections.json: {}", e);
                Vec::new()
            }
        }
    }

    /// 接続設定の一覧を上書き保存する。
    pub fn save_all(configs: &[SmbConnectionConfig]) -> Result<(), AppError> {
        let path = connections_file_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
        }
        let json = serde_json::to_string_pretty(configs)
            .map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))?;
        std::fs::write(&path, json).map_err(|e| AppError::Io(std::io::Error::other(e.to_string())))
    }

    /// パスワードを DPAPI で暗号化して保存する。
    pub fn save_password(server: &str, share: &str, password: &str) -> Result<(), AppError> {
        use crate::domain::auth::{AuthToken, TokenStorage};
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let key = password_key(server, share);
        let storage = DpapiTokenStorage::with_key(&key);
        // AuthToken の access_token フィールドにパスワードを仮置きする
        let token = AuthToken {
            access_token: password.to_string(),
            refresh_token: None,
            expires_at: None,
            user_display_name: None,
            user_email: None,
        };
        storage.save(&token)
    }

    /// 保存済みパスワードを復号して返す。
    pub fn load_password(server: &str, share: &str) -> Option<String> {
        use crate::domain::auth::TokenStorage;
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let key = password_key(server, share);
        let storage = DpapiTokenStorage::with_key(&key);
        match storage.load() {
            Ok(Some(token)) => Some(token.access_token),
            Ok(None) => None,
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
    pub fn delete_password(server: &str, share: &str) -> Result<(), AppError> {
        use crate::domain::auth::TokenStorage;
        use crate::infrastructure::auth::dpapi_token_storage::DpapiTokenStorage;
        let key = password_key(server, share);
        let storage = DpapiTokenStorage::with_key(&key);
        storage.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
