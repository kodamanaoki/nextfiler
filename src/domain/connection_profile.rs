use crate::domain::credential::CredentialKind;
use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};

/// 接続先の非秘匿メタデータ（ホスト・ポート・ユーザー名等 + 資格情報種別への参照）。
///
/// 秘匿部（パスワード・パスフレーズ・トークン）は含まず、[`crate::domain::credential::Credential`]
/// として [`crate::domain::credential::CredentialStore`] に別途 DPAPI 暗号化保存する。プロファイル
/// 自体は平文 JSON で永続化してよい（接続一覧を復号なしに表示できる）。
///
/// スキーム横断で共通のため、SMB のアドホックな `SmbConnectionConfig` を置き換え、SFTP / FTP /
/// WebDAV など今後のプロトコル FS でもそのまま流用できる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    /// URL スキーム（`"smb"` / `"sftp"` / `"ftp"` / `"webdav"` 等）。
    pub scheme: String,
    /// ホスト名（SMB のサーバー名など）。
    pub host: String,
    /// ポート番号（既定ポートを使う場合は `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// スキーム固有のパス要素（SMB の共有名など）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// ユーザー名（匿名接続なら `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// ドメイン（Windows ドメイン等、任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// 表示名（UI 用、任意）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// 紐づく資格情報の種別（資格情報を保存していなければ `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
}

impl ConnectionProfile {
    /// 資格情報ストアのキー（DPAPI ファイル名の基）を導出する。
    ///
    /// `<scheme>_<host>[_<path>]` を、ファイル名に使えない文字をアンダースコアへ置換して生成する。
    /// SMB では `scheme="smb"` / `host=server` / `path=Some(share)` となり、旧実装の
    /// `smb_<server>_<share>` と完全一致する（既存 DPAPI ファイルをそのまま解決できる）。
    pub fn credential_key(&self) -> String {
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
        let mut key = format!("{}_{}", sanitize(&self.scheme), sanitize(&self.host));
        if let Some(path) = &self.path {
            key.push('_');
            key.push_str(&sanitize(path));
        }
        key
    }

    /// 同一の接続先（scheme / host / path）を指すかを返す。重複エントリの判定に使う。
    pub fn same_endpoint(&self, other: &ConnectionProfile) -> bool {
        self.scheme == other.scheme && self.host == other.host && self.path == other.path
    }
}

/// 接続プロファイル（非秘匿メタデータ）の永続化 trait。
///
/// 具体実装は infrastructure 層（JSON ファイル）に置く。秘匿部を含まないため暗号化は不要。
pub trait ConnectionProfileStore: Send + Sync {
    /// 保存済みプロファイルの一覧を返す。未保存なら空リスト。
    fn load_all(&self) -> Vec<ConnectionProfile>;
    /// プロファイル一覧を上書き保存する。
    fn save_all(&self, profiles: &[ConnectionProfile]) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smb_profile(server: &str, share: &str) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "smb".to_string(),
            host: server.to_string(),
            port: None,
            path: Some(share.to_string()),
            username: Some("user".to_string()),
            domain: None,
            display_name: None,
            credential_kind: Some(CredentialKind::UsernamePassword),
        }
    }

    #[test]
    fn test_credential_key_matches_legacy_smb_format() {
        // 旧実装 `smb_<sanitize(server)>_<sanitize(share)>` と一致すること。
        let profile = smb_profile("my-server.local", "share name");
        assert_eq!(profile.credential_key(), "smb_my-server_local_share_name");
    }

    #[test]
    fn test_credential_key_alphanumeric_unchanged() {
        let profile = smb_profile("server1", "share1");
        assert_eq!(profile.credential_key(), "smb_server1_share1");
    }

    #[test]
    fn test_credential_key_without_path() {
        let mut profile = smb_profile("host", "share");
        profile.path = None;
        assert_eq!(profile.credential_key(), "smb_host");
    }

    #[test]
    fn test_same_endpoint() {
        let a = smb_profile("srv", "docs");
        let mut b = smb_profile("srv", "docs");
        b.username = Some("different".to_string());
        assert!(a.same_endpoint(&b), "username 違いでも接続先は同一");

        let c = smb_profile("srv", "other");
        assert!(!a.same_endpoint(&c));
    }

    #[test]
    fn test_roundtrip_serialization() {
        let profile = smb_profile("fileserver", "projects");
        let json = serde_json::to_string(&profile).unwrap();
        let restored: ConnectionProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, profile);
    }

    #[test]
    fn test_optional_fields_omitted_when_none() {
        let profile = ConnectionProfile {
            scheme: "smb".to_string(),
            host: "h".to_string(),
            port: None,
            path: None,
            username: None,
            domain: None,
            display_name: None,
            credential_kind: None,
        };
        let value: serde_json::Value = serde_json::to_value(&profile).unwrap();
        assert!(value.get("port").is_none());
        assert!(value.get("username").is_none());
        assert!(value.get("credential_kind").is_none());
        assert_eq!(value["scheme"], "smb");
        assert_eq!(value["host"], "h");
    }
}
