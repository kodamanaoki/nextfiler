use crate::domain::auth::{AuthToken, REDACTED};
use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// The kind of credential.
///
/// An identifier that does not contain the secret part of a [`Credential`]. It is recorded as
/// metadata in the connection profile ([`crate::domain::connection_profile::ConnectionProfile`])
/// and used to tell the UI and the reconnection processing "which kind of credential should be
/// decrypted".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialKind {
    /// User name + password (SMB / FTP / WebDAV, etc.).
    UsernamePassword,
    /// Private key file + passphrase (SFTP, etc.).
    PrivateKey,
    /// Delegates signing to an SSH agent (OpenSSH agent / Pageant) (SFTP, #949).
    SshAgent,
    /// Access key ID + secret access key (S3 / S3-compatible, #407).
    AccessKey,
    /// Account name + API token (Seafile, #2537).
    ApiToken,
    /// Account name + saved session (MEGA, #2536).
    MegaSession,
    /// OAuth 2.0 token (cloud storage).
    Oauth,
}

/// A common abstraction of credentials, independent of the protocol.
///
/// It represents an OAuth token, user name + password, and private key + passphrase with a single
/// type. A new protocol FS gets credential management (DPAPI-encrypted storage and decryption on
/// reconnection) just by choosing the corresponding variant and linking it to a connection
/// profile.
///
/// In the future, schemes such as access key + secret (S3, #407) can also be extended by adding a
/// variant.
///
/// # Persistence format
///
/// It is turned into JSON with an adjacent tag via `#[serde(tag = "type", content = "data")]`. The
/// structure is clearly different (the presence of the `type` field) from the legacy "bare
/// [`AuthToken`] JSON" (OAuth) and "JSON that stuffs a password into an [`AuthToken`]" (SMB), so
/// the reading side can tell old from new and migrate lazily.
///
/// # Debug
///
/// `Debug` is implemented by hand so that the secret parts (password, passphrase, secret key,
/// token, session, OAuth tokens) are redacted (#2888). Types that embed a credential, such as the
/// connection holders' `Registration`, derive `Debug` and go through this implementation.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum Credential {
    /// User name + password. `domain` is an optional item such as a Windows domain.
    UsernamePassword {
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        domain: Option<String>,
        password: String,
    },
    /// Private key file + passphrase. `key_path` is the path of the local private key file.
    PrivateKey {
        username: String,
        key_path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passphrase: Option<String>,
    },
    /// SSH agent authentication (#949). Both the key and the location of the signing key belong to
    /// the agent, so this variant itself **contains no secret information** (only the user name).
    SshAgent { username: String },
    /// Access key ID + secret access key (S3 / S3-compatible, #407).
    ///
    /// `access_key_id` is a non-secret identifier (AWS's `AKIA…`) and appears as is in the
    /// `Credential=` of AWS Signature Version 4. `secret_access_key` is the secret part.
    ///
    /// `region` is not the authentication information itself, but it **enters the credential scope
    /// of the signature**, so it is held as a set with the secret key (AWS has `ap-northeast-1` and
    /// the like, Cloudflare R2 has `auto`, MinIO defaults to `us-east-1`). If it is off, the
    /// signature is rejected with `SignatureDoesNotMatch`.
    AccessKey {
        access_key_id: String,
        secret_access_key: String,
        region: String,
    },
    /// Account name + API token (Seafile, #2537).
    ///
    /// **The password is not saved.** For a user with 2FA enabled, a saved password cannot be
    /// reused (a one-time code is needed every time), and the token is one per user and the same
    /// value is returned at every sign-in, so holding only the token is enough to reconnect.
    /// `username` is a non-secret account name (an email address), and `token` is the secret part.
    ApiToken { username: String, token: String },
    /// Account name + saved session (MEGA, #2536).
    ///
    /// `session` is the base64url of the byte sequence for saving a MEGA session (the SDK
    /// `dumpsession` format. `0x01 || ECB(session key, master key) || sid`). **The master key does
    /// not enter in plaintext**, and enters only wrapped with the session key that only the server
    /// holds (even so, together with `sid` it is a secret that can resume the session, so storage is
    /// encrypted with DPAPI).
    ///
    /// **The password is not saved.** For an account with 2FA enabled, a saved password cannot be
    /// reused (a one-time code is needed every time), and the session alone can resume. `username`
    /// is a non-secret account name (an email address), and `session` is the secret part.
    MegaSession { username: String, session: String },
    /// An OAuth 2.0 token. Holds an existing [`AuthToken`] as is.
    Oauth(AuthToken),
}

impl Credential {
    /// Returns the kind of this credential.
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

    /// Returns the non-secret user name (`None` for OAuth, which does not hold one).
    ///
    /// The S3 access key ID has the same standing as "a non-secret name that identifies a
    /// connection", so it is returned from here (it is carried in the `username` of the connection
    /// profile and also appears in the canonical URL in the form `s3://AKIA…@host/…`).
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

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Credential::UsernamePassword {
                username,
                domain,
                password: _,
            } => f
                .debug_struct("UsernamePassword")
                .field("username", username)
                .field("domain", domain)
                .field("password", &REDACTED)
                .finish(),
            Credential::PrivateKey {
                username,
                key_path,
                passphrase,
            } => f
                .debug_struct("PrivateKey")
                .field("username", username)
                .field("key_path", key_path)
                .field("passphrase", &passphrase.as_ref().map(|_| REDACTED))
                .finish(),
            Credential::SshAgent { username } => f
                .debug_struct("SshAgent")
                .field("username", username)
                .finish(),
            Credential::AccessKey {
                access_key_id,
                secret_access_key: _,
                region,
            } => f
                .debug_struct("AccessKey")
                .field("access_key_id", access_key_id)
                .field("secret_access_key", &REDACTED)
                .field("region", region)
                .finish(),
            Credential::ApiToken { username, token: _ } => f
                .debug_struct("ApiToken")
                .field("username", username)
                .field("token", &REDACTED)
                .finish(),
            Credential::MegaSession {
                username,
                session: _,
            } => f
                .debug_struct("MegaSession")
                .field("username", username)
                .field("session", &REDACTED)
                .finish(),
            // AuthToken's own Debug redacts the tokens.
            Credential::Oauth(token) => f.debug_tuple("Oauth").field(token).finish(),
        }
    }
}

impl From<AuthToken> for Credential {
    fn from(token: AuthToken) -> Self {
        Credential::Oauth(token)
    }
}

/// The persistence trait of secret credentials (independent of the method).
///
/// The concrete implementation is placed in the infrastructure layer (DPAPI encryption + a local
/// file). That one instance corresponds to one credential (one key) is aligned with the existing
/// [`crate::domain::auth::TokenStorage`].
pub trait CredentialStore: Send + Sync {
    /// Encrypts and saves a credential.
    fn save(&self, credential: &Credential) -> Result<(), AppError>;
    /// Decrypts and returns the saved credential. `None` if nothing is saved.
    fn load(&self) -> Result<Option<Credential>, AppError>;
    /// Deletes the saved credential. Does nothing if it does not exist.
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

        // The access key ID is a non-secret identifier, so it is exposed as username.
        let access_key = Credential::AccessKey {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "secret".to_string(),
            region: "ap-northeast-1".to_string(),
        };
        assert_eq!(access_key.username(), Some("AKIAEXAMPLE"));

        let oauth = Credential::Oauth(sample_oauth_token());
        assert_eq!(oauth.username(), None);
    }

    /// Asserts that neither `{:?}` nor `{:#?}` of `cred` contains `secret`, and that both
    /// contain every string in `visible`.
    fn assert_debug_redacts(cred: &Credential, secret: &str, visible: &[&str]) {
        for out in [format!("{cred:?}"), format!("{cred:#?}")] {
            assert!(!out.contains(secret), "secret leaked: {out}");
            assert!(out.contains(REDACTED), "{out}");
            for v in visible {
                assert!(out.contains(v), "{v} missing: {out}");
            }
        }
    }

    #[test]
    fn test_debug_redacts_secrets() {
        let up = Credential::UsernamePassword {
            username: "alice".to_string(),
            domain: Some("CORP".to_string()),
            password: "pw-secret".to_string(),
        };
        assert_debug_redacts(&up, "pw-secret", &["UsernamePassword", "alice", "CORP"]);

        let pk = Credential::PrivateKey {
            username: "bob".to_string(),
            key_path: PathBuf::from("C:/keys/id_ed25519"),
            passphrase: Some("pp-secret".to_string()),
        };
        assert_debug_redacts(&pk, "pp-secret", &["PrivateKey", "bob", "id_ed25519"]);

        let access_key = Credential::AccessKey {
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: "sk-secret".to_string(),
            region: "ap-northeast-1".to_string(),
        };
        assert_debug_redacts(
            &access_key,
            "sk-secret",
            &["AccessKey", "AKIAEXAMPLE", "ap-northeast-1"],
        );

        let api_token = Credential::ApiToken {
            username: "tester@example.com".to_string(),
            token: "token-secret".to_string(),
        };
        assert_debug_redacts(
            &api_token,
            "token-secret",
            &["ApiToken", "tester@example.com"],
        );

        let mega = Credential::MegaSession {
            username: "tester@example.com".to_string(),
            session: "session-secret".to_string(),
        };
        assert_debug_redacts(
            &mega,
            "session-secret",
            &["MegaSession", "tester@example.com"],
        );
    }

    #[test]
    fn test_debug_redacts_oauth_tokens() {
        let mut token = sample_oauth_token();
        token.access_token = "access-secret".to_string();
        token.refresh_token = Some("refresh-secret".to_string());
        let cred = Credential::Oauth(token);
        assert_debug_redacts(&cred, "access-secret", &["Oauth", "alice@example.com"]);
        assert_debug_redacts(&cred, "refresh-secret", &["Oauth", "alice@example.com"]);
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
        // With agent authentication, both the key and the signing are on the agent side, so this
        // pins that no secret information (password / passphrase / key path) appears in the
        // persisted JSON.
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
        // The region enters the credential scope of the signature, so it must be persisted as a set
        // with the secret key. If it is dropped, the signature after restoration gives
        // SignatureDoesNotMatch.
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
        // The password is not saved (with 2FA a password cannot be reused).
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
        // The password is not saved (with 2FA a password cannot be reused).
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
        // Thanks to the adjacent tag, the new format always has "type". It is used to tell it apart
        // from the old "bare AuthToken JSON".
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
        // The old OAuth token file (bare AuthToken JSON) cannot be interpreted as a Credential.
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
