pub mod connection;

use crate::domain::credential::Credential;
use crate::domain::error::AppError;
use std::path::Path;

/// Manages the connection lifecycle to SMB shares.
/// The file operations themselves are delegated to the existing `LocalFileSystem`, and
/// this manager only establishes and drops connections and checks their state.
pub struct SmbConnectionManager;

impl SmbConnectionManager {
    /// Establishes a connection to a UNC path (`\\server\share`).
    ///
    /// When `credential` is `None`, or of a kind SMB cannot handle (anything other than
    /// [`Credential::UsernamePassword`]), no credential is passed and the connection is tried with
    /// the default credentials of the logon session (it is not anonymous; the contract is
    /// `connection::connect_share`).
    pub fn connect(
        server: &str,
        share: &str,
        credential: Option<&Credential>,
    ) -> Result<(), AppError> {
        let unc_path = format!(r"\\{}\{}", server, share);
        let (username, password, domain) = match credential {
            Some(Credential::UsernamePassword {
                username,
                domain,
                password,
            }) => (
                Some(username.as_str()),
                Some(password.as_str()),
                domain.as_deref(),
            ),
            _ => (None, None, None),
        };
        connection::connect_share(&unc_path, username, password, domain)
    }

    /// Drops the connection to a UNC path.
    pub fn disconnect(server: &str, share: &str) -> Result<(), AppError> {
        let unc_path = format!(r"\\{}\{}", server, share);
        connection::disconnect_share(&unc_path)
    }

    /// Returns whether a connection to the given server and share name is already established.
    pub fn is_connected(server: &str, share: &str) -> bool {
        let unc_path = format!(r"\\{}\{}", server, share);
        connection::is_share_connected(&unc_path)
    }

    /// Returns `(server, share)` when the path is a UNC path.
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
