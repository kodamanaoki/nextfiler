use crate::domain::auth::AuthToken;
use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 資格情報の種別。
///
/// [`Credential`] の秘匿部を含まない識別子で、接続プロファイル
/// （[`crate::domain::connection_profile::ConnectionProfile`]）へメタデータとして記録し、
/// 「どの種別の資格情報を復号すべきか」を UI や再接続処理へ伝えるために使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialKind {
    /// ユーザー名 + パスワード（SMB / FTP / WebDAV 等）。
    UsernamePassword,
    /// 秘密鍵ファイル + パスフレーズ（SFTP 等）。
    PrivateKey,
    /// SSH エージェント（OpenSSH agent / Pageant）に署名を委ねる（SFTP、#949）。
    SshAgent,
    /// アクセスキー ID + シークレットアクセスキー（S3 / S3 互換、#407）。
    AccessKey,
    /// ログイン名 + API トークン（Seafile、#2537）。
    ApiToken,
    /// ログイン名 + 保存したセッション（MEGA、#2536）。
    MegaSession,
    /// OAuth 2.0 トークン（クラウドストレージ）。
    Oauth,
}

/// プロトコル非依存の資格情報の共通抽象。
///
/// OAuth トークン・ユーザー名+パスワード・秘密鍵+パスフレーズを単一の型で表現する。
/// 新しいプロトコル FS は、対応する variant を選んで接続プロファイルへ紐づけるだけで
/// 資格情報管理（DPAPI 暗号化保存・再接続時の復号）を得られる。
///
/// 将来的にアクセスキー + シークレット（S3、#407）のような方式も variant 追加で拡張できる。
///
/// # 永続化フォーマット
///
/// `#[serde(tag = "type", content = "data")]` による隣接タグ付きで JSON 化する。
/// 旧来の「素の [`AuthToken`] JSON」（OAuth）や「[`AuthToken`] へパスワードを詰めた JSON」（SMB）
/// とは構造が明確に異なる（`type` フィールドの有無）ため、読み込み側で新旧を判別して
/// 遅延移行できる。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Credential {
    /// ユーザー名 + パスワード。`domain` は Windows ドメイン等の任意項目。
    UsernamePassword {
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain: Option<String>,
        password: String,
    },
    /// 秘密鍵ファイル + パスフレーズ。`key_path` はローカルの秘密鍵ファイルパス。
    PrivateKey {
        username: String,
        key_path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passphrase: Option<String>,
    },
    /// SSH エージェント認証（#949）。鍵も署名鍵の所在もエージェントが持つため、
    /// この variant 自体は**秘匿情報を含まない**（ユーザー名のみ）。
    SshAgent { username: String },
    /// アクセスキー ID + シークレットアクセスキー（S3 / S3 互換、#407）。
    ///
    /// `access_key_id` は非秘匿の識別子（AWS の `AKIA…`）で、AWS Signature Version 4 の
    /// `Credential=` にそのまま現れる。`secret_access_key` が秘匿部。
    ///
    /// `region` は認証情報そのものではないが**署名の資格情報スコープに入る**ため、
    /// 秘密鍵と 1 組で持つ（AWS は `ap-northeast-1` 等、Cloudflare R2 は `auto`、
    /// MinIO は既定 `us-east-1`）。ずれると署名が `SignatureDoesNotMatch` で弾かれる。
    AccessKey {
        access_key_id: String,
        secret_access_key: String,
        region: String,
    },
    /// ログイン名 + API トークン（Seafile、#2537）。
    ///
    /// **パスワードは保存しない。** 2FA が有効な利用者ではパスワードを保存しても再利用できず
    /// （毎回ワンタイムコードが要る）、トークンは利用者ごとに 1 本でログインのたびに同じ値が
    /// 返るので、トークンだけを持てば再接続できる。`username` は非秘匿のログイン名
    /// （メールアドレス）で、`token` が秘匿部。
    ApiToken { username: String, token: String },
    /// ログイン名 + 保存したセッション（MEGA、#2536）。
    ///
    /// `session` は MEGA のセッションの保存用バイト列（SDK `dumpsession` 形式。`0x01 ||
    /// ECB(セッション鍵, マスター鍵) || sid`）の base64url。**マスター鍵は平文では入らず**、
    /// サーバーだけが持つセッション鍵で包まれた形でしか入らない（それでも `sid` と合わせれば
    /// セッションを再開できる秘密なので、保存は DPAPI で暗号化する）。
    ///
    /// **パスワードは保存しない。** 2FA が有効なアカウントではパスワードを保存しても再利用できず
    /// （毎回ワンタイムコードが要る）、セッションだけで再開できる。`username` は非秘匿のログイン名
    /// （メールアドレス）で、`session` が秘匿部。
    MegaSession { username: String, session: String },
    /// OAuth 2.0 トークン。既存の [`AuthToken`] をそのまま保持する。
    Oauth(AuthToken),
}

impl Credential {
    /// この資格情報の種別を返す。
    pub fn kind(&self) -> CredentialKind {
        match self {
            Credential::UsernamePassword { .. } => CredentialKind::UsernamePassword,
            Credential::PrivateKey { .. } => CredentialKind::PrivateKey,
            Credential::SshAgent { .. } => CredentialKind::SshAgent,
            Credential::AccessKey { .. } => CredentialKind::AccessKey,
            Credential::ApiToken { .. } => CredentialKind::ApiToken,
            Credential::MegaSession { .. } => CredentialKind::MegaSession,
            Credential::Oauth(_) => CredentialKind::Oauth,
        }
    }

    /// 非秘匿のユーザー名を返す（OAuth は保持しないため `None`）。
    ///
    /// S3 のアクセスキー ID は「接続を識別する非秘匿の名前」として同じ位置づけなので
    /// ここから返す（接続プロファイルの `username` に載り、`s3://AKIA…@host/…` の形で
    /// 正規 URL にも現れる）。
    pub fn username(&self) -> Option<&str> {
        match self {
            Credential::UsernamePassword { username, .. }
            | Credential::PrivateKey { username, .. }
            | Credential::SshAgent { username }
            | Credential::ApiToken { username, .. }
            | Credential::MegaSession { username, .. } => Some(username.as_str()),
            Credential::AccessKey { access_key_id, .. } => Some(access_key_id.as_str()),
            Credential::Oauth(_) => None,
        }
    }
}

impl From<AuthToken> for Credential {
    fn from(token: AuthToken) -> Self {
        Credential::Oauth(token)
    }
}

/// 秘匿資格情報の永続化 trait（方式非依存）。
///
/// 具体実装は infrastructure 層（DPAPI 暗号化 + ローカルファイル）に置く。1 インスタンスが
/// 1 つの資格情報（1 キー）に対応する点は既存の [`crate::domain::auth::TokenStorage`] と揃える。
pub trait CredentialStore: Send + Sync {
    /// 資格情報を暗号化して保存する。
    fn save(&self, credential: &Credential) -> Result<(), AppError>;
    /// 保存済み資格情報を復号して返す。未保存なら `None`。
    fn load(&self) -> Result<Option<Credential>, AppError>;
    /// 保存済み資格情報を削除する。存在しなければ何もしない。
    fn delete(&self) -> Result<(), AppError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_oauth_token() -> AuthToken {
        AuthToken {
            access_token: "at".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at: None,
            user_display_name: Some("Alice".to_string()),
            user_email: Some("alice@example.com".to_string()),
            organization_name: None,
        }
    }

    #[test]
    fn test_kind_matches_variant() {
        let up = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        };
        assert_eq!(up.kind(), CredentialKind::UsernamePassword);

        let pk = Credential::PrivateKey {
            username: "u".to_string(),
            key_path: PathBuf::from("/home/u/.ssh/id"),
            passphrase: None,
        };
        assert_eq!(pk.kind(), CredentialKind::PrivateKey);

        let agent = Credential::SshAgent {
            username: "u".to_string(),
        };
        assert_eq!(agent.kind(), CredentialKind::SshAgent);

        let access_key = Credential::AccessKey {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "us-east-1".to_string(),
        };
        assert_eq!(access_key.kind(), CredentialKind::AccessKey);

        let oauth = Credential::Oauth(sample_oauth_token());
        assert_eq!(oauth.kind(), CredentialKind::Oauth);
    }

    #[test]
    fn test_username_accessor() {
        let up = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "secret".to_string(),
        };
        assert_eq!(up.username(), Some("alice"));

        let pk = Credential::PrivateKey {
            username: "bob".to_string(),
            key_path: PathBuf::from("key"),
            passphrase: Some("pp".to_string()),
        };
        assert_eq!(pk.username(), Some("bob"));

        let agent = Credential::SshAgent {
            username: "carol".to_string(),
        };
        assert_eq!(agent.username(), Some("carol"));

        // アクセスキー ID は非秘匿の識別子なので username として露出する。
        let access_key = Credential::AccessKey {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "ap-northeast-1".to_string(),
        };
        assert_eq!(access_key.username(), Some("AKIAEXAMPLE"));

        let oauth = Credential::Oauth(sample_oauth_token());
        assert_eq!(oauth.username(), None);
    }

    #[test]
    fn test_from_auth_token_wraps_oauth() {
        let cred: Credential = sample_oauth_token().into();
        assert_eq!(cred.kind(), CredentialKind::Oauth);
    }

    #[test]
    fn test_username_password_roundtrip() {
        let cred = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "s3cr3t".to_string(),
        };
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
    }

    #[test]
    fn test_private_key_roundtrip() {
        let cred = Credential::PrivateKey {
            username: "bob".to_string(),
            key_path: PathBuf::from("C:/keys/id_ed25519"),
            passphrase: Some("pp".to_string()),
        };
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
    }

    #[test]
    fn test_ssh_agent_roundtrip() {
        let cred = Credential::SshAgent {
            username: "carol".to_string(),
        };
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
    }

    #[test]
    fn test_ssh_agent_carries_no_secret() {
        // エージェント認証は鍵も署名もエージェント側にあるため、永続化 JSON に
        // 秘匿情報（パスワード／パスフレーズ／鍵パス）が現れないことを固定する。
        let cred = Credential::SshAgent {
            username: "carol".to_string(),
        };
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert_eq!(value["type"], "SshAgent");
        let data = value["data"].as_object().unwrap();
        assert_eq!(data.len(), 1, "SshAgent must carry username only: {data:?}");
        assert_eq!(data["username"], "carol");
    }

    #[test]
    fn test_access_key_roundtrip() {
        let cred = Credential::AccessKey {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
            region: "ap-northeast-1".to_string(),
        };
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
    }

    #[test]
    fn test_access_key_carries_region() {
        // リージョンは署名の資格情報スコープに入るため、秘密鍵と 1 組で永続化されること。
        // 落とすと復元後の署名が SignatureDoesNotMatch になる。
        let cred = Credential::AccessKey {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "auto".to_string(),
        };
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert_eq!(value["type"], "AccessKey");
        assert_eq!(value["data"]["region"], "auto");
    }

    #[test]
    fn test_api_token_roundtrip() {
        let cred = Credential::ApiToken {
            username: "tester@example.com".to_string(),
            token: "0123456789abcdef0123456789abcdef01234567".to_string(),
        };
        assert_eq!(cred.kind(), CredentialKind::ApiToken);
        assert_eq!(cred.username(), Some("tester@example.com"));
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert_eq!(value["type"], "ApiToken");
        // パスワードは保存しない（2FA ではパスワードを再利用できない）。
        assert!(value["data"].get("password").is_none());
    }

    #[test]
    fn test_mega_session_roundtrip() {
        let cred = Credential::MegaSession {
            username: "tester@example.com".to_string(),
            session: "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyAhIiMkJSYnKCkqKywtLi8w".to_string(),
        };
        assert_eq!(cred.kind(), CredentialKind::MegaSession);
        assert_eq!(cred.username(), Some("tester@example.com"));
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert_eq!(value["type"], "MegaSession");
        // パスワードは保存しない（2FA ではパスワードを再利用できない）。
        assert!(value["data"].get("password").is_none());
    }

    #[test]
    fn test_oauth_roundtrip() {
        let cred = Credential::Oauth(sample_oauth_token());
        let json = serde_json::to_string(&cred).unwrap();
        let restored: Credential = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, cred);
    }

    #[test]
    fn test_tagged_format_has_type_field() {
        // 隣接タグ付きにより新形式は必ず "type" を持つ。旧「素の AuthToken JSON」との判別に使う。
        let cred = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        };
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert_eq!(value["type"], "UsernamePassword");
        assert!(value.get("data").is_some());
    }

    #[test]
    fn test_bare_auth_token_json_is_not_credential() {
        // 旧 OAuth トークンファイル（素の AuthToken JSON）は Credential として解釈できない。
        let bare = serde_json::to_string(&sample_oauth_token()).unwrap();
        assert!(serde_json::from_str::<Credential>(&bare).is_err());
    }

    #[test]
    fn test_username_password_omits_none_domain() {
        let cred = Credential::UsernamePassword {
            username: "u".to_string(),
            domain: None,
            password: "p".to_string(),
        };
        let value: serde_json::Value = serde_json::to_value(&cred).unwrap();
        assert!(value["data"].get("domain").is_none());
    }
}
