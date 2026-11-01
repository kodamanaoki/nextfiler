//! A read-only pseudo file system that supplies the contents of the "WSL" section (`wsl://`)
//! (#658).
//!
//! When the tree's "WSL" section heading is opened in the ListView, it lists the registered WSL
//! distributions (`Ubuntu` etc.) as items. It is a synthetic view with no real file system, and
//! lists from the same source ([`wsl_distributions`]) as the tree's section-child construction
//! (`build_tree_roots`).
//!
//! The `FileItem.path` of each item is a **real UNC path** of the form `\\wsl.localhost\<name>`,
//! so browsing below it rides directly on the existing local file system (UNC-aware). No file
//! system implementation of its own is needed; the pseudo file system is required only for the
//! list directly under the heading.
//!
//! ## Why the listing is done through the registry
//!
//! Enumerating the shares of `\\wsl.localhost\` as a server returns nothing (WSL's 9P provider does
//! not answer share enumeration; confirmed on a real machine). `wsl.exe --list` involves starting a
//! process and is slow. So the registration information under
//! `HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss` is read directly. It is only a registry
//! read, so even on a machine without WSL installed "0 items" comes back instantly and startup is
//! not slowed down.
//!
//! ## Do not use the shell API
//!
//! Both the display name and the icon are decided **without touching the real UNC path**. Passing
//! `SHGetFileInfo` etc. to `\\wsl.localhost\<name>` triggers a 9P mount and starts the distribution
//! (even `docker-desktop` gets dragged in). The display name uses the registry's
//! `DistributionName` as it is.
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::WSL_UNC_PREFIX;
use crate::infrastructure::registry::{RegKey, enum_subkeys};
use std::path::PathBuf;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

/// The pseudo path of `wsl://` itself.
pub const WSL_ROOT_PATH: &str = "wsl://";

/// The registry key under which the registered distributions are listed (per user).
const LXSS_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss";

/// The `State` value that means "installed and usable". A distribution being installed or removed
/// has another value, and is left out because it cannot be opened even if it is listed.
const STATE_INSTALLED: u32 = 1;

/// One registered WSL distribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistribution {
    /// The registry's `DistributionName` (`Ubuntu-24.04` etc.). Used as the display name as it is.
    pub name: String,
    /// The UNC path that is the entrance to the file system (`\\wsl.localhost\Ubuntu-24.04`).
    pub unc_path: PathBuf,
}

/// Returns the registered WSL distributions in ascending order of name. Empty when WSL is not
/// installed.
///
/// The subkeys directly under `Lxss` are GUIDs, and their order has no meaning. They are sorted by
/// name so that the display does not wobble from run to run (case-insensitive; a pair such as
/// `Ubuntu` and `Ubuntu-24.04` lines up stably).
///
/// `docker-desktop` etc. created by Docker Desktop are not excluded either. As with `wsl --list`
/// and Explorer's "Linux" node, what is registered is shown as it is.
pub fn wsl_distributions() -> Vec<WslDistribution> {
    let mut out: Vec<WslDistribution> = enum_subkeys(HKEY_CURRENT_USER, LXSS_KEY)
        .into_iter()
        .filter_map(|guid| {
            let key = RegKey::open(HKEY_CURRENT_USER, &format!("{LXSS_KEY}\\{guid}"))?;
            // Some versions may have no `State`, so when it cannot be read it falls to the
            // "installed" side (it does less harm to open one that opens than to drop it from the
            // list just because it could not be read).
            if key
                .read_dword("State")
                .is_some_and(|s| s != STATE_INSTALLED)
            {
                return None;
            }
            let name = key.read_string("DistributionName")?;
            // A separator in the name would break the UNC hierarchy (a share name is 1 segment).
            if name.contains(['\\', '/']) {
                return None;
            }
            Some(WslDistribution {
                unc_path: PathBuf::from(format!("{WSL_UNC_PREFIX}{name}")),
                name,
            })
        })
        .collect();
    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

/// Builds the items directly under the "WSL" section (`wsl://`) (#658).
///
/// It is injected as a closure into the unified pseudo file system
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem). When the Vec is
/// empty, the section heading itself is not shown (the wiring is in `build_tree_roots`).
pub fn build_wsl_children() -> Vec<FileItem> {
    wsl_distributions()
        .into_iter()
        .map(|d| FileItem::new(d.name, d.unc_path, FileType::Directory, 0, None, 0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::{VirtualPath, is_wsl_distro_root};

    /// The enumeration of the real registry must satisfy the invariants. The count and the names of
    /// specific distributions are environment-dependent (0 items when WSL is not installed), so
    /// they are not asserted.
    #[test]
    fn enumerated_distributions_are_well_formed() {
        for d in wsl_distributions() {
            assert!(!d.name.is_empty(), "name is empty");
            assert!(
                !d.name.contains(['\\', '/']),
                "share name is 1 segment: {:?}",
                d.name
            );
            assert_eq!(
                d.unc_path,
                PathBuf::from(format!("{WSL_UNC_PREFIX}{}", d.name)),
                "UNC is built as canonical prefix + name"
            );
            // The assembled UNC must mesh with the domain side's "exactly a share root" check.
            // If this drifts, the parent no longer becomes `wsl://`, and tree sync and the
            // breadcrumbs break.
            assert!(
                is_wsl_distro_root(&d.unc_path),
                "not recognized as a share root: {}",
                d.unc_path.display()
            );
            assert_eq!(
                VirtualPath::Physical(d.unc_path.clone()).parent(),
                Some(VirtualPath::Physical(PathBuf::from(WSL_ROOT_PATH))),
                "the parent of a share root is the WSL section"
            );
        }
    }

    /// They must line up stably in ascending name order (case-insensitive), not depending on the
    /// registry's GUID order.
    #[test]
    fn distributions_are_sorted_by_name() {
        let names: Vec<String> = wsl_distributions().into_iter().map(|d| d.name).collect();
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(names, sorted);
    }

    /// The list and `build_wsl_children` must look at the same source (the display name is
    /// `DistributionName`).
    #[test]
    fn children_mirror_the_distribution_list() {
        let dists = wsl_distributions();
        let children = build_wsl_children();
        assert_eq!(children.len(), dists.len());
        for (item, d) in children.iter().zip(dists.iter()) {
            assert_eq!(item.name, d.name);
            assert_eq!(item.path, d.unc_path);
            assert_eq!(item.file_type, FileType::Directory);
        }
    }
}
