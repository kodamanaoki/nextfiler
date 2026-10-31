//! The child list for the read-only pseudo file system that supplies the contents of the "Devices"
//! section (`devices://`) (#1401).
//!
//! When the "Devices" heading of the tree is opened in the ListView, the WPD (MTP/PTP) devices
//! connected right now are enumerated as items. It is a synthetic view without a real file system,
//! and it enumerates from the same source ([`connected_devices`]) as the section-children
//! construction of the tree (`build_tree_roots`).
//!
//! The `FileItem.path` of each item is the **canonical URL** `wpd://<device name>/`, and when it is
//! opened from the heading's list,
//! [`VirtualPath::child_for_listing_item`](crate::domain::virtual_path::VirtualPath::child_for_listing_item)
//! restores it as the location as it is (as with `pinned://` / `tag://`, the value of the row is
//! the complete location).
//!
//! The enumeration does not talk to the devices (it only reads the PnP list the OS holds), so it
//! may be called from the UI thread.

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::{DEVICES_URL_PREFIX, VirtualPath};
use crate::infrastructure::wpd_filesystem::connected_devices;
use std::path::PathBuf;

/// The `devices://` pseudo path itself.
pub const DEVICES_ROOT_PATH: &str = DEVICES_URL_PREFIX;

/// The canonical URL of the entrance of one device (`wpd://<name>/`).
pub fn device_root_url(name: &str) -> String {
    VirtualPath::Wpd {
        device: name.to_string(),
        path: "/".to_string(),
    }
    .to_canonical_url()
}

/// Builds the items directly under the "Devices" section (`devices://`) (#1401).
///
/// It is injected as a closure into the unified pseudo file system
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem). Unlike WSL, the
/// heading is shown even with 0 devices (devices are plugged and unplugged after startup, and the
/// heading is the entrance), so when there are none it simply returns an empty Vec.
pub fn build_devices_children() -> Vec<FileItem> {
    connected_devices()
        .into_iter()
        .map(|d| {
            FileItem::new(
                d.name.clone(),
                PathBuf::from(device_root_url(&d.name)),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `path` of an item is the canonical `wpd://` URL, and restoring it gives the root of that
    /// device. It round-trips even when the name contains spaces, parentheses or Japanese.
    #[test]
    fn device_root_url_round_trips_to_the_device_root() {
        for name in ["Pixel 8", "Pixel 8 (2)", "私のスマホ", "A%B"] {
            let url = device_root_url(name);
            assert!(url.starts_with("wpd://"), "{url}");
            assert_eq!(
                VirtualPath::from_string(&url),
                VirtualPath::Wpd {
                    device: name.to_string(),
                    path: "/".to_string()
                },
                "{name:?} -> {url}"
            );
        }
    }

    /// A child of the heading fits the heading's hierarchy: the parent of the child's location is
    /// `devices://`.
    #[test]
    fn device_root_parent_is_the_section() {
        let root = VirtualPath::from_string(&device_root_url("Pixel 8"));
        assert_eq!(
            root.parent(),
            Some(VirtualPath::Physical(PathBuf::from(DEVICES_ROOT_PATH)))
        );
    }

    /// The children of a real enumeration satisfy the invariant (the count depends on the
    /// environment, so it is not asserted).
    #[test]
    fn enumerated_children_are_device_roots() {
        for item in build_devices_children() {
            assert_eq!(item.file_type, FileType::Directory);
            assert_eq!(item.path, PathBuf::from(device_root_url(&item.name)));
        }
    }
}
