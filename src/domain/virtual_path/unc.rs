//! Recognizing the shape of a UNC path that has no share name (`\\HOST`, the server only) (#1489).
//!
//! Rust's `std::path` does not turn `\\HOST` into a `Prefix::UNC` (it reads a path as UNC only
//! when both the server name and the share name are non-empty). So `is_smb()` is false for
//! `\\HOST`, and `Path::parent()` returns something equivalent to `\`. This module is the single
//! source of the "exactly a server" test.
//!
//! Enumerating the shares (WNet) is the job of the infrastructure side
//! ([`server_share_filesystem`](crate::infrastructure::server_share_filesystem)); all that lives
//! here is the knowledge of the shape.

use std::path::Path;

/// The parsing name of the shell's "Network" node at the end of the tree.
/// The parent of `\\HOST` is this node (to match the tree hierarchy).
pub const NETWORK_SHELL_PARSING_NAME: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Returns the host name if `path` is **exactly** a server with no share name (`\\HOST` /
/// `\\HOST\` / `//HOST` / `//HOST/`). A path at or below a share (`\\HOST\share`), separators
/// alone (`\\` / `\\\\`), a drive, a verbatim path (`\\?\UNC\...` / `\\.\`) and a relative path
/// give `None`.
///
/// It does not panic on a non-ASCII host name (`\\サーバー`) either. It confirms that the first
/// 2 characters are ASCII separators before cutting the rest, so it never straddles a character
/// boundary.
pub fn unc_server_root(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let mut chars = s.chars();
    if !is_sep(chars.next()?) || !is_sep(chars.next()?) {
        return None;
    }
    let rest = chars.as_str();
    // A single trailing separator is tolerated as a notation variant (`\\HOST\`).
    let host = rest.strip_suffix(is_sep).unwrap_or(rest);
    // `\\?\` / `\\.\` are device namespaces, not hosts.
    if host.is_empty() || host.contains(is_sep) || host == "?" || host == "." {
        return None;
    }
    Some(host.to_string())
}

/// Returns `(server, share)` if the path starts with a UNC prefix (`\\server\share` /
/// `\\?\UNC\server\share`). It looks at `Prefix::UNC | VerbatimUNC`, so `//server/share` and
/// non-ASCII names take the same branch (the same test as `is_smb()`). Note that it also returns
/// for a path below the share — whether it is **exactly** a share root is for the caller to
/// decide, for example by `Path::parent()` being `None`.
pub fn unc_share_parts(path: &Path) -> Option<(String, String)> {
    use std::path::{Component, Prefix};
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => Some((
                server.to_string_lossy().to_string(),
                share.to_string_lossy().to_string(),
            )),
            _ => None,
        },
        _ => None,
    }
}

/// Returns `(server, share)` if `path` is **exactly** an ordinary UNC share root
/// (`\\server\share`). A path below it (`\\server\share\sub`) and a WSL distribution
/// (`\\wsl.localhost\Ubuntu`, which is 9P rather than SMB and needs neither a connection nor
/// credentials) give `None`.
///
/// Used to decide which paths get an SMB connection (a credentials prompt) before the share is
/// opened (#1489).
pub fn unc_share_root(path: &Path) -> Option<(String, String)> {
    if path.parent().is_some() || super::is_wsl_distro_root(path) {
        return None;
    }
    unc_share_parts(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn unc_share_root_matches_only_the_share_itself() {
        assert_eq!(
            unc_share_root(&PathBuf::from(r"\\h\s")),
            Some(("h".to_string(), "s".to_string()))
        );
        assert_eq!(
            unc_share_root(&PathBuf::from("//h/s")),
            Some(("h".to_string(), "s".to_string()))
        );
        for input in [
            r"\\h\s\sub",
            r"\\h",
            r"C:\",
            r"\\wsl.localhost\Ubuntu",
            r"\\wsl$\Ubuntu",
        ] {
            assert_eq!(unc_share_root(&PathBuf::from(input)), None, "input={input}");
        }
    }

    #[test]
    fn unc_server_root_accepts_bare_server_only() {
        for (input, host) in [
            (r"\\h", "h"),
            (r"\\h\", "h"),
            ("//h", "h"),
            ("//h/", "h"),
            (r"\\サーバー", "サーバー"),
            (r"\\192.168.0.1", "192.168.0.1"),
        ] {
            assert_eq!(
                unc_server_root(&PathBuf::from(input)).as_deref(),
                Some(host),
                "input={input}"
            );
        }
        for input in [
            r"\\h\s",
            r"\\h\s\",
            r"\\",
            r"\\\\",
            r"\\\h",
            r"C:\",
            r"\\?\UNC\h\s",
            r"\\?\C:\",
            r"\\.\",
            "h",
            "",
            r"\h",
        ] {
            assert_eq!(
                unc_server_root(&PathBuf::from(input)),
                None,
                "input={input:?}"
            );
        }
    }
}
