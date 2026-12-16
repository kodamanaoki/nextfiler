//! Recognizing the shape of a UNC path that points at a WSL distribution share (#658).
//!
//! The WSL file system appears as a UNC share named `\\wsl.localhost\<distribution name>`.
//! `\\wsl$\<name>` is the older alias for the same thing and still resolves on current Windows,
//! so it is **accepted** (it shows up in paths copied from the Explorer address bar), but the
//! only form this code generates is [`WSL_UNC_PREFIX`].
//!
//! All that lives here is the pure test for "is this exactly a share root"; finding out which
//! distributions are actually registered (a registry scan) is the job of the infrastructure side
//! ([`wsl_root_filesystem`](crate::infrastructure::wsl_root_filesystem)).
//! [`VirtualPath::parent`](crate::domain::virtual_path::VirtualPathOps::parent) needs a
//! domain-side test to connect the parent of a share root to the "WSL" section heading, so only
//! the knowledge of the shape is split out into this module.

use std::path::Path;

/// The canonical UNC prefix used for generation (Microsoft's currently recommended form).
pub const WSL_UNC_PREFIX: &str = r"\\wsl.localhost\";

/// The older alias, accepted but never generated. `wsl$` is a **server name**, not a share name,
/// so its `$` does not mean what the `$` of a hidden share means (`\\wsl$\Ubuntu` = the share
/// `Ubuntu` on the server `wsl$`).
pub const WSL_UNC_PREFIX_LEGACY: &str = r"\\wsl$\";

/// Returns the distribution name if `path` is **exactly** the share root of a WSL distribution
/// (`\\wsl.localhost\Ubuntu` / `\\wsl$\Ubuntu`). A path below it (`...\Ubuntu\home`) or the prefix
/// alone (`\\wsl.localhost\`) gives `None`.
///
/// UNC server and share names are case-insensitive, so the prefix is matched case-insensitively
/// too.
///
/// `Path::file_name()` returns `None` for a share root (it ends in a prefix plus a root), so the
/// code that produces a display name would fall back to the raw UNC string. This function is the
/// single source of the friendly name "Ubuntu" (tab name, breadcrumbs).
pub fn wsl_distro_name(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let distro = [WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY]
        .iter()
        .find_map(|prefix| {
            // With a non-ASCII server name (`\\サーバー\共有`), byte `prefix.len()` does not fall on
            // a character boundary, so `&s[..prefix.len()]` panics. With `get`, an out-of-boundary
            // slice falls through to `None`.
            let head = s.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| &s[prefix.len()..])
        })?;
    // A trailing separator is tolerated as a notation variant of the share root
    // (`\\wsl.localhost\Ubuntu\`).
    let distro = distro.trim_end_matches('\\');
    (!distro.is_empty() && !distro.contains('\\')).then(|| distro.to_string())
}

/// Whether `path` is exactly the share root of a WSL distribution (the predicate form of
/// [`wsl_distro_name`]).
pub fn is_wsl_distro_root(path: &Path) -> bool {
    wsl_distro_name(path).is_some()
}

/// Whether `path` is a WSL distribution share root or anything below it (#3386).
///
/// The server name is matched case-insensitively and `/` is accepted as a separator. The extended
/// form (`\\?\UNC\wsl.localhost\...`) is accepted too: `read_link` keeps it for a long target. The
/// prefix alone (no distribution name) is not under a share.
pub fn is_under_wsl_share(path: &Path) -> bool {
    const EXTENDED_UNC: &str = r"\\?\UNC\";
    let mut s = path.to_string_lossy().replace('/', "\\");
    if s.get(..EXTENDED_UNC.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(EXTENDED_UNC))
    {
        s = format!(r"\\{}", &s[EXTENDED_UNC.len()..]);
    }
    [WSL_UNC_PREFIX, WSL_UNC_PREFIX_LEGACY]
        .iter()
        .any(|prefix| {
            // `get`, not a slice: a non-ASCII server name must not panic (see `wsl_distro_name`).
            let Some(head) = s.get(..prefix.len()) else {
                return false;
            };
            head.eq_ignore_ascii_case(prefix)
                && s[prefix.len()..]
                    .split('\\')
                    .next()
                    .is_some_and(|distro| !distro.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn accepts_share_root_of_both_prefixes() {
        for (p, name) in [
            (r"\\wsl.localhost\Ubuntu", "Ubuntu"),
            (r"\\wsl.localhost\Ubuntu-24.04", "Ubuntu-24.04"),
            (r"\\wsl.localhost\docker-desktop", "docker-desktop"),
            (r"\\wsl$\Ubuntu", "Ubuntu"),
            // A trailing separator is still a share root.
            (r"\\wsl.localhost\Ubuntu\", "Ubuntu"),
            (r"\\wsl$\Ubuntu\", "Ubuntu"),
            // UNC server and share names are case-insensitive. The distribution name itself is
            // returned with the spelling it has in the registry (because it is used for display).
            (r"\\WSL.LOCALHOST\Ubuntu", "Ubuntu"),
            (r"\\WSL$\Ubuntu", "Ubuntu"),
        ] {
            assert!(is_wsl_distro_root(&PathBuf::from(p)), "{p}");
            assert_eq!(wsl_distro_name(&PathBuf::from(p)).as_deref(), Some(name));
        }
    }

    #[test]
    fn rejects_descendants_and_other_unc() {
        for p in [
            // A path below it is not a share root (its parent is the directory one level up, as
            // usual).
            r"\\wsl.localhost\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu\home\user",
            // The prefix alone, with no distribution name.
            r"\\wsl.localhost\",
            r"\\wsl.localhost",
            r"\\wsl$\",
            // A UNC path on another server, a local path, a pseudo root.
            r"\\server\share",
            r"\\wsl.localhost.example.com\share",
            r"C:\Users",
            "wsl://",
            "drives://",
            // Non-ASCII server names. The byte position at the prefix length does not fall on a
            // character boundary, so a naive `&s[..n]` **panics** (it cuts in the middle of the
            // 2nd character of `\\サ`).
            r"\\サーバー\共有",
            r"\\日本語サーバ\share\folder",
            "あ",
        ] {
            assert!(!is_wsl_distro_root(&PathBuf::from(p)), "{p}");
            assert_eq!(wsl_distro_name(&PathBuf::from(p)), None, "{p}");
        }
    }

    /// Fails when: a share root or a path below it is not under the share, or the bare prefix, a
    /// look-alike server name, a local path or a non-ASCII server name is.
    #[test]
    fn is_under_wsl_share_truth_table() {
        for (p, expected) in [
            (r"\\wsl.localhost\Ubuntu", true),
            (r"\\wsl.localhost\Ubuntu\home\a", true),
            (r"\\wsl$\Ubuntu\home", true),
            (r"\\WSL.LOCALHOST\Ubuntu\x", true),
            ("//wsl.localhost/Ubuntu/home", true),
            (r"\\?\UNC\wsl.localhost\Ubuntu\home", true),
            (r"\\?\unc\wsl$\Ubuntu", true),
            (r"\\?\UNC\wsl.localhost\", false),
            (r"\\?\UNC\server\share", false),
            (r"\\?\C:\wsl.localhost\Ubuntu", false),
            (r"\\wsl.localhost\", false),
            (r"\\wsl.localhost", false),
            (r"\\wsl$\", false),
            (r"\\wsl.localhostx\a", false),
            (r"\\server\share", false),
            (r"\\サーバー\共有", false),
            (r"C:\wsl.localhost\Ubuntu", false),
        ] {
            assert_eq!(is_under_wsl_share(Path::new(p)), expected, "{p}");
        }
    }
}
