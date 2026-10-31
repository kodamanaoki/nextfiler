//! WPD (Windows Portable Devices) = the file system of MTP/PTP devices (#1401).
//!
//! Phones and digital cameras connected over USB are handled as `wpd://<device name>/<storage>/…`.
//! It implements the foundation's
//! [`ConnectionProvider`](crate::domain::connection_provider::ConnectionProvider) (connection file
//! system foundation, #890, [`crate::infrastructure::connection_filesystem`]) with the WPD COM API
//! and combines it with [`ConnectionPool`] + [`ConnectionFileSystem`] to get an
//! `Arc<dyn FileSystem>`.
//!
//! The shell namespace (the devices that appear under "This PC" in Explorer) is not used because
//! it has no route to read or write the contents from a shell item (`open_read` / `as_writable` of
//! `ShellFileSystem`), and the MTP parsing name (`\\?\usb#…`) contains `\`, which also breaks the
//! parent computation.
//!
//! - [`com`] — a thin layer over WPD COM (enumerate, open, read/write, delete, rename).
//! - [`object_tree`] — resolution of an in-device path to an object ID, and its cache.
//! - [`provider`] — the WPD implementation of `ConnectionProvider` (for one device).
//! - [`transfer`] — the `Read` / `Write` bridge of a transfer stream.
//! - [`devices`] — enumeration and naming of the connected devices, and resolution of `wpd://`.
//!
//! [`ConnectionPool`]: crate::infrastructure::connection_filesystem::ConnectionPool
//! [`ConnectionFileSystem`]: crate::infrastructure::connection_filesystem::ConnectionFileSystem

mod com;
mod devices;
mod object_tree;
mod provider;
mod transfer;

pub use devices::{
    DeviceChanges, WpdDeviceEntry, WpdDevices, connected_devices, diff_device_snapshots,
    try_connected_devices,
};
pub use provider::WPD_SCHEME;
