//! A read-only pseudo file system that supplies the contents of the "Pinned" section
//! (`pinned://`).
//!
//! When the tree's "Pinned" section heading is opened in the ListView, it lists the folders the
//! user has pinned (#657) as items. It is a synthetic view with no real file system, and lists from
//! the same source ([`PinnedFolderManager`]) as the tree's section-child construction
//! (`build_tree_roots`).
//!
//! Pins are held as the canonical URL string of a `VirtualPath`, so local and cloud pins are
//! handled alike. The `FileItem.path` of each item is that canonical URL string itself, and when
//! it is opened in the ListView it is restored to the real path with `VirtualPath::from_string`
//! and navigated to (`listview_notify_handler`).
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::application::pinned_folder_manager::PinnedFolderManager;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

/// The pseudo path of `pinned://` itself.
pub const PINNED_ROOT_PATH: &str = "pinned://";

/// The list of canonical URLs of the default pins seeded on first launch (Desktop / Downloads /
/// Documents).
///
/// Resolves the real path with `SHGetKnownFolderPath` and returns it as the canonical URL string
/// of a `VirtualPath` (`file://…`), so that the storage / round-trip format is the same as for
/// user pins. A folder that could not be obtained is skipped. This is a default of its own, not
/// linked to Explorer's Quick access (#657).
pub fn default_pinned_paths() -> Vec<String> {
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, KF_FLAG_DEFAULT,
        SHGetKnownFolderPath,
    };
    let mut out = Vec::new();
    for rfid in [&FOLDERID_Desktop, &FOLDERID_Downloads, &FOLDERID_Documents] {
        unsafe {
            let Ok(pwstr) = SHGetKnownFolderPath(rfid, KF_FLAG_DEFAULT, None) else {
                continue;
            };
            if pwstr.is_null() {
                continue;
            }
            let path = pwstr.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(pwstr.0 as *const _));
            if path.is_empty() {
                continue;
            }
            out.push(VirtualPath::Physical(PathBuf::from(path)).to_canonical_url());
        }
    }
    out
}

/// Decides the display name of one pin (a canonical URL).
///
/// For a local real folder, the **shell display name** (the same display as Explorer, including
/// the localized names derived from `desktop.ini` such as `デスクトップ` and `ダウンロード`) takes
/// priority. When it cannot be obtained (non-local, or unresolvable), it falls back to the last
/// segment of the canonical URL.
///
/// The shell display name accesses the real path, so a caller that can block on a disconnected
/// drive etc. must wrap it in
/// [`drives_root_filesystem::with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors).
pub fn pinned_display_name(path: &str) -> String {
    let vpath = VirtualPath::from_string(path);
    if let VirtualPath::Physical(p) = &vpath {
        // A WSL distribution share (`\\wsl.localhost\Ubuntu`) is not put through shell
        // resolution, because `SHGetFileInfoW` would trigger a 9P mount and start the
        // distribution; the distribution name, the same as the registry registration name, is
        // returned instead (#658).
        if let Some(distro) = crate::domain::virtual_path::wsl_distro_name(p) {
            return distro;
        }
        if let Some(name) =
            crate::infrastructure::drives_root_filesystem::shell_display_name(&p.to_string_lossy())
        {
            return name;
        }
    }
    let display = vpath.address_bar_path();
    display
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or(display)
}

/// Builds the items directly under the "Pinned" section (`pinned://`) in insertion order
/// (#657 / #664).
///
/// The `FileItem.path` of a local pin is the **absolute path of the real entity** (so that double
/// click / transfer / role resolution work through the same route as an ordinary local item, per
/// the #657 review). A cloud pin holds the canonical URL string that can round-trip (because
/// `to_path_buf()` collapses to an ID on GD/Box and loses information). It is injected as a
/// closure into the unified pseudo file system
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem).
pub fn build_pinned_children(manager: &Option<Arc<PinnedFolderManager>>) -> Vec<FileItem> {
    let Some(mgr) = manager else {
        return Vec::new();
    };
    // Keep the shell display name resolution from showing a dialog or blocking on an unready /
    // disconnected drive.
    crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
        mgr.get()
            .iter()
            .map(|path| {
                let vpath = VirtualPath::from_string(path);
                let item_path = match &vpath {
                    VirtualPath::Physical(p) => p.clone(),
                    _ => PathBuf::from(path),
                };
                FileItem::new(
                    pinned_display_name(path),
                    item_path,
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_no_manager_lists_nothing() {
        assert!(build_pinned_children(&None).is_empty());
    }

    #[test]
    fn test_lists_pins_in_insertion_order() {
        let mgr = Arc::new(PinnedFolderManager::new());
        mgr.add("C:\\Users\\foo\\Desktop".to_string());
        mgr.add("gdrive://root".to_string());
        let items = build_pinned_children(&Some(mgr));
        assert_eq!(
            paths(&items),
            vec!["C:\\Users\\foo\\Desktop", "gdrive://root"]
        );
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
    }

    #[test]
    fn test_display_name_falls_back_to_last_segment_for_cloud() {
        // A non-local (cloud) pin has no shell display name, so the last segment is used.
        assert_eq!(pinned_display_name("gdrive://root"), "Google Drive");
        // A local path that does not exist fails shell resolution and falls back to the last
        // segment.
        assert_eq!(
            pinned_display_name("file://C:/no/such/dir/MyFolder"),
            "MyFolder"
        );
    }

    /// When a WSL distribution share is pinned, the display name must not go through shell
    /// resolution and must return the registry registration name (= the distribution name)
    /// (#658 review P1).
    ///
    /// Going through `shell_display_name` makes `SHGetFileInfoW` trigger a 9P mount, so a single
    /// pin would start the distribution at launch. A name that does not exist takes the same route,
    /// so if it fell through to shell resolution, nothing but the last segment would be returned.
    #[test]
    fn test_wsl_pin_display_name_skips_shell_resolution() {
        for (canonical, expected) in [
            (r"file://wsl.localhost/Ubuntu", "Ubuntu"),
            (r"file://wsl.localhost/Ubuntu-24.04", "Ubuntu-24.04"),
            // The same rule applies to an unregistered name (the shell is not queried).
            (r"file://wsl.localhost/NoSuchDistro", "NoSuchDistro"),
        ] {
            assert_eq!(pinned_display_name(canonical), expected, "{canonical}");
        }
    }

    #[test]
    fn test_local_pin_item_path_is_native() {
        // The item.path of a local pin saved as a canonical URL (file://) becomes the absolute path
        // of the real entity (so that navigation / transfer / role resolution go through the same
        // route as an ordinary local item, #657).
        let mgr = Arc::new(PinnedFolderManager::new());
        // A pin saved in the canonical form (the form that to_canonical_url generates).
        let canonical =
            VirtualPath::Physical(PathBuf::from("C:\\Users\\foo\\Desktop")).to_canonical_url();
        mgr.add(canonical);
        mgr.add("gdrive://root".to_string());
        let items = build_pinned_children(&Some(mgr));
        assert_eq!(items[0].path, PathBuf::from("C:\\Users\\foo\\Desktop"));
        // A cloud pin stays a canonical URL that can round-trip.
        assert_eq!(items[1].path, PathBuf::from("gdrive://root"));
    }
}
