use crate::domain::credential::CredentialKind;
use crate::domain::error::AppError;
use serde::{Deserialize, Serialize};

/// Non-secret metadata of a connection target (host, port, user name, etc. + a reference to the
/// credential kind).
///
/// It does not contain the secret parts (password, passphrase, token), which are stored separately
/// as a [`crate::domain::credential::Credential`] in the
/// [`crate::domain::credential::CredentialStore`], encrypted with DPAPI. The profile itself may be
/// persisted as plain JSON (the connection list can be displayed without decryption).
///
/// Because it is common across schemes, it replaces SMB's ad-hoc `SmbConnectionConfig` and can be
/// reused as is by future protocol FSes such as SFTP / FTP / WebDAV.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    /// The URL scheme (`"smb"` / `"sftp"` / `"ftp"` / `"webdav"`, etc.).
    pub scheme: String,
    /// The host name (such as the server name of SMB).
    pub host: String,
    /// The port number (`None` when the default port is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// A scheme-specific path element (such as the share name of SMB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The user name (`None` if there is none). **Whether this value is `None` does not correspond
    /// to an anonymous connection.** How anonymity is decided differs per protocol:
    /// - FTP: an anonymous connection also has a credential. It is a `UsernamePassword` for the
    ///   `anonymous` sign-in, this value is `Some("anonymous")`, and
    ///   [`credential_kind`](Self::credential_kind) is also the same as for a normal connection.
    ///   Whether it is anonymous is decided by the content of the credential (whether it logs in as
    ///   `anonymous`).
    /// - WebDAV: decided by the presence of a credential. An anonymous connection has no credential
    ///   (`credential_kind` is `None`), and this value is also `None`.
    /// - SMB: `None` does not mean anonymous — if a saved credential exists it is used, and if not,
    ///   no credential is passed (`docs/dev/specs/filesystem/smb.md` §3.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The domain (such as a Windows domain, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The display name (for the UI, optional).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The kind of the associated credential (`None` if no credential is saved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
}

impl ConnectionProfile {
    /// Derives the key of the credential store (the basis of the DPAPI file name).
    ///
    /// Generates `<scheme>_<host>[_p<port>][_<path>]`, replacing characters that cannot be used in a
    /// file name with underscores. `port` is part of the identity of the connection target, and
    /// different ports point at different credentials, so it is always included in the key (for
    /// example, `sftp://host:22` and `sftp://host:2222` are distinguished, preventing the credential
    /// from being mixed up or overwritten). The port segment is prefixed with `p` to avoid a
    /// collision with `path`.
    ///
    /// When `port=None` the port segment is omitted, so for SMB (`scheme="smb"` / `host=server` /
    /// `port=None` / `path=Some(share)`) it matches `smb_<server>_<share>` of the old implementation
    /// exactly (existing DPAPI files can be resolved as they are).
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
        if let Some(port) = self.port {
            key.push_str(&format!("_p{}", port));
        }
        if let Some(path) = &self.path {
            key.push('_');
            key.push_str(&sanitize(path));
        }
        key
    }

    /// Returns the endpoint notation in the form `scheme://host[:port]` (#1593).
    ///
    /// For display, so that the retired error ([`AppError::FileSystemRetired`]) can tell "what was
    /// let go of". The user name is not included — the identity of an endpoint is (scheme, host,
    /// port), and this keeps fragments of credentials out of error messages and logs.
    pub fn endpoint_url(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{}", self.scheme, self.host, port),
            None => format!("{}://{}", self.scheme, self.host),
        }
    }

    /// Returns whether this points at the same connection target (scheme / host / port / path). Used
    /// to judge duplicate entries.
    ///
    /// `port` is also included in the identity. Different ports are different services, and
    /// credentials must not be shared between them.
    pub fn same_endpoint(&self, other: &ConnectionProfile) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.port == other.port
            && self.path == other.path
    }
}

/// The persistence trait of connection profiles (non-secret metadata).
///
/// The concrete implementation is placed in the infrastructure layer (a JSON file). It contains no
/// secret part, so encryption is unnecessary.
pub trait ConnectionProfileStore: Send + Sync {
    /// Returns the list of saved profiles. An empty list if nothing is saved.
    fn load_all(&self) -> Vec<ConnectionProfile>;
    /// Overwrites and saves the profile list.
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
        // Must match the old implementation `smb_<sanitize(server)>_<sanitize(share)>`.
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

    fn sftp_profile(host: &str, port: Option<u16>) -> ConnectionProfile {
        ConnectionProfile {
            scheme: "sftp".to_string(),
            host: host.to_string(),
            port,
            path: None,
            username: Some("user".to_string()),
            domain: None,
            display_name: None,
            credential_kind: Some(CredentialKind::PrivateKey),
        }
    }

    #[test]
    fn test_credential_key_includes_port() {
        // port is part of the identity. Different ports must give different keys (to prevent mixing
        // up credentials).
        let a = sftp_profile("host", Some(22));
        let b = sftp_profile("host", Some(2222));
        assert_eq!(a.credential_key(), "sftp_host_p22");
        assert_eq!(b.credential_key(), "sftp_host_p2222");
        assert_ne!(a.credential_key(), b.credential_key());
    }

    #[test]
    fn test_credential_key_port_none_omits_segment() {
        // With port=None the port segment is omitted (a requirement to keep compatibility with the
        // old SMB keys).
        let profile = sftp_profile("host", None);
        assert_eq!(profile.credential_key(), "sftp_host");
    }

    #[test]
    fn test_credential_key_port_disambiguated_from_path() {
        // Thanks to the `p` prefix, port=22 and path="22" must not collide.
        let with_port = sftp_profile("host", Some(22));
        let mut with_path = sftp_profile("host", None);
        with_path.path = Some("22".to_string());
        assert_eq!(with_port.credential_key(), "sftp_host_p22");
        assert_eq!(with_path.credential_key(), "sftp_host_22");
        assert_ne!(with_port.credential_key(), with_path.credential_key());
    }

    #[test]
    fn test_same_endpoint() {
        let a = smb_profile("srv", "docs");
        let mut b = smb_profile("srv", "docs");
        b.username = Some("different".to_string());
        assert!(
            a.same_endpoint(&b),
            "the connection target is the same even if username differs"
        );

        let c = smb_profile("srv", "other");
        assert!(!a.same_endpoint(&c));
    }

    #[test]
    fn test_same_endpoint_distinguishes_port() {
        // Different ports are treated as different connection targets and must not share credentials.
        let a = sftp_profile("host", Some(22));
        let b = sftp_profile("host", Some(2222));
        assert!(
            !a.same_endpoint(&b),
            "a different port is a different connection target"
        );

        let c = sftp_profile("host", Some(22));
        assert!(a.same_endpoint(&c));

        // port=None and port=Some are also distinguished.
        let d = sftp_profile("host", None);
        assert!(!a.same_endpoint(&d));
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
