//! Path constants of the "Cloud Drives" section (`cloud://`) pseudo root.
//!
//! When the `cloud://` heading is opened in the ListView, the roots of the cloud services enabled
//! in the settings (SharePoint / OneDrive / Google Drive / Dropbox / Box) are enumerated (#656).
//! The descriptors of the cloud services (label / root path / SVG / enabled check / root
//! VirtualPath) and `build_cloud_children`, which builds the direct children, are gathered in
//! [`scheme_registry`](crate::application::navigator), which is merged with the section
//! definitions (#777).
//! This module holds only the path constant of the section pseudo root, and pairs with
//! `drives_root_filesystem` / `pinned_root_filesystem`.

/// The `cloud://` pseudo path itself.
pub const CLOUD_ROOT_PATH: &str = "cloud://";
