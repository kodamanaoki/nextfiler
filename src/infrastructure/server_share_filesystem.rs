//! A read-only pseudo file system that supplies the share list directly under a server
//! (`\\HOST`) (#1489).
//!
//! The children of the shell "Network" node at the end of the tree are `\\HOST` (servers that have
//! no shares), and dropping this to the local file system's `FindFirstFileW("\\HOST\*")` cannot
//! enumerate shares. This file system handles `\\HOST` **exactly** and nothing else, enumerates
//! the disk shares (`\\HOST\share`) with `WNetOpenEnumW` / `WNetEnumResourceW`, and returns them as
//! `FileType::Directory` items. The `path` of each item is a real UNC path, so the inside of a
//! share rides on the existing local file system (UNC-aware).
//!
//! ## Measured values and the choice of enumeration method
//!
//! - Against a known NAS, it returned only the disk shares in 8ms (administrative shares such as
//!   `IPC$` do not appear).
//! - For a nonexistent host, Open fails after **2.7 seconds** with 1707
//!   (`RPC_S_INVALID_NET_ADDR`).
//! - The method of walking the servers under a workgroup with `NetServerEnum` / WNet depends on
//!   the SMB1 browser service, and on current Windows 6118 (`ERROR_NO_BROWSER_SERVERS_FOUND`)
//!   comes back after **9.9 seconds**. It is not used (the entrance to the server list is outside
//!   the territory of this file system).
//!
//! **Do not call it on the UI thread.** It can block for several seconds on an unknown host, and
//! longer depending on the state of the NAS. The premise is that both the list and the tree
//! expansion are called from a job (a background thread), and the caller upholds it.
//!
//! Read-only (`as_writable` / `as_compressible` stay the default `None`).

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::unc_server_root;
use crate::infrastructure::smb_filesystem::connection::map_wnet_error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, NO_ERROR, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::WNet::{
    NETRESOURCEW, RESOURCE_GLOBALNET, RESOURCETYPE_DISK, RESOURCEUSAGE_CONTAINER, WNetCloseEnum,
    WNetEnumResourceW, WNetOpenEnumW,
};
use windows::core::PWSTR;

/// The buffer passed to one `WNetEnumResourceW` (about 16 KiB, tens of items. If it is not enough,
/// `ERROR_MORE_DATA` returns the needed amount, so it is widened and retried).
pub(crate) const ENUM_BUFFER_BYTES: usize = 16 * 1024;

/// The file system for the share list directly under `\\HOST`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ServerShareFileSystem;

impl ServerShareFileSystem {
    pub fn new() -> Self {
        Self
    }
}

/// Makes sure `WNetCloseEnum` is called (shared with the enumeration of known servers, #2561).
pub(crate) struct EnumHandle(pub(crate) HANDLE);

impl Drop for EnumHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WNetCloseEnum(self.0);
        }
    }
}

/// One resource obtained by a WNet enumeration (only those that have an `lpRemoteName`).
pub(crate) struct WNetEntry {
    /// `lpRemoteName` (`\\HOST\share` etc.).
    pub(crate) remote: String,
    /// `lpProvider` (the network provider name). `None` if null.
    pub(crate) provider: Option<String>,
}

/// The reason [`read_all_entries`] could not read to the end.
pub(crate) enum EnumStop {
    Cancelled,
    Failed(WIN32_ERROR),
}

/// Reads an opened enumeration to the end and collects the resources that have an `lpRemoteName`.
/// Shared by the share list (this file system) and the enumeration of known servers (#2561
/// `known_network_hosts`), and the buffer handling lives only here.
pub(crate) fn read_all_entries(
    handle: &EnumHandle,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<WNetEntry>, EnumStop> {
    let mut out = Vec::new();
    // NETRESOURCEW requires an 8-byte boundary, so the buffer is allocated as u64.
    let mut buffer: Vec<u64> = vec![0; ENUM_BUFFER_BYTES / 8];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(EnumStop::Cancelled);
        }
        let mut count: u32 = u32::MAX;
        let mut size: u32 = (buffer.len() * 8) as u32;
        // SAFETY: `buffer` is a valid write destination of at least `size` bytes, and `handle` is
        // an opened enumeration.
        let result = unsafe {
            WNetEnumResourceW(
                handle.0,
                &mut count,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                &mut size,
            )
        };
        if result == ERROR_NO_MORE_ITEMS {
            return Ok(out);
        }
        if result == ERROR_MORE_DATA {
            // The needed amount is returned in `size`. Widen and redo (so nothing is missed).
            buffer = vec![0; (size as usize).div_ceil(8).max(buffer.len() * 2)];
            continue;
        }
        if result != NO_ERROR {
            return Err(EnumStop::Failed(result));
        }
        // SAFETY: on success, `count` NETRESOURCEW structures line up at the head of `buffer`. What
        //         the strings point to is also inside `buffer`, and is finished being read here
        //         before the next call overwrites it.
        let entries = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr() as *const NETRESOURCEW, count as usize)
        };
        for entry in entries {
            if entry.lpRemoteName.is_null() {
                continue;
            }
            // SAFETY: same as above (null-terminated UTF-16, valid while `buffer` is alive).
            let remote = unsafe { entry.lpRemoteName.to_string() }.unwrap_or_default();
            let provider = if entry.lpProvider.is_null() {
                None
            } else {
                // SAFETY: same as above.
                unsafe { entry.lpProvider.to_string() }.ok()
            };
            out.push(WNetEntry { remote, provider });
        }
    }
}

/// Extracts the share name from an enumerated `lpRemoteName` (`\\HOST\share`). `None` for one that
/// does not start with `\\`, has an empty host or share name, or has a share name containing a
/// separator (a deeper hierarchy).
///
/// The host part is not checked. If WNet returns a spelling different from the input (a different
/// case, or an FQDN reduced to a NetBIOS name), checking would discard every row and become
/// indistinguishable from "empty". What was enumerated is the input's host, so the caller builds
/// the location of each row from the input's host.
fn share_name_of(remote_name: &str) -> Option<String> {
    let rest = remote_name.strip_prefix(r"\\")?;
    let (host, share) = rest.split_once('\\')?;
    (!host.is_empty() && !share.is_empty() && !share.contains(['\\', '/']))
        .then(|| share.to_string())
}

/// Enumerates the shares (disks) of `\\host` with WNet and returns them in ascending name order
/// (ignoring case).
fn enumerate_shares(host: &str, cancel: Option<&AtomicBool>) -> Result<Vec<FileItem>, AppError> {
    let server = format!(r"\\{host}");
    let mut server_wide: Vec<u16> = server.encode_utf16().chain(std::iter::once(0)).collect();
    let container = NETRESOURCEW {
        dwScope: RESOURCE_GLOBALNET,
        dwType: RESOURCETYPE_DISK,
        dwUsage: RESOURCEUSAGE_CONTAINER.0,
        lpRemoteName: PWSTR(server_wide.as_mut_ptr()),
        ..Default::default()
    };

    let mut handle = HANDLE::default();
    let opened = unsafe {
        WNetOpenEnumW(
            RESOURCE_GLOBALNET,
            RESOURCETYPE_DISK,
            Default::default(),
            Some(&container),
            &mut handle,
        )
    };
    if opened != NO_ERROR {
        return Err(map_wnet_error(opened, &server));
    }
    let handle = EnumHandle(handle);

    let entries = read_all_entries(&handle, cancel).map_err(|stop| match stop {
        EnumStop::Cancelled => AppError::OperationCancelled,
        EnumStop::Failed(code) => map_wnet_error(code, &server),
    })?;
    let mut items: Vec<FileItem> = entries
        .iter()
        .filter_map(|entry| share_name_of(&entry.remote))
        .map(|share| {
            FileItem::new(
                share.clone(),
                PathBuf::from(format!(r"\\{host}\{share}")),
                FileType::Directory,
                0,
                None,
                0,
            )
        })
        .collect();
    items.sort_by_key(|i| i.name.to_lowercase());
    Ok(items)
}

impl FileSystem for ServerShareFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // Anything other than its own root (`\\HOST`) cannot be enumerated. If a recursively
        // enumerating consumer followed a child (`\\HOST\share`) with this file system and it kept
        // returning the same list, it would recurse infinitely, so it stops with an error.
        let Some(host) = unc_server_root(path) else {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        };
        sink.push_batch(enumerate_shares(&host, cancel)?);
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        unc_server_root(path).is_some()
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// The display name, such as for a tab name, is the host name.
    fn get_display_name(&self, path: &Path) -> Option<String> {
        unc_server_root(path)
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        let Some(host) = unc_server_root(path) else {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        };
        Ok(FileItem::new(
            host,
            path.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::collect_directory;

    /// Anything other than its own root (`\\HOST`) is rejected on all three routes: enumeration,
    /// existence check and `get_item`. If this loosens, a recursively enumerating consumer follows
    /// a share (`\\h\s`) with this file system and recurses infinitely.
    #[test]
    fn server_fs_rejects_paths_outside_its_root() {
        let fs = ServerShareFileSystem::new();
        for p in [
            r"\\h\s",
            r"\\h\s\sub",
            r"C:\",
            "",
            "drives://",
            r"\\?\UNC\h\s",
            "h",
        ] {
            let path = Path::new(p);
            assert!(
                matches!(collect_directory(&fs, path), Err(AppError::PathNotFound(_))),
                "list: {p:?}"
            );
            assert!(!fs.exists(path), "exists: {p:?}");
            assert!(fs.get_item(path).is_err(), "get_item: {p:?}");
        }
        assert!(fs.exists(Path::new(r"\\h")));
        assert_eq!(fs.get_display_name(Path::new(r"\\h")).as_deref(), Some("h"));
    }

    #[test]
    fn share_name_of_takes_the_single_share_segment() {
        assert_eq!(share_name_of(r"\\H\Docs").as_deref(), Some("Docs"));
        // It is not discarded even if the spelling of the host part differs from the input (FQDN →
        // NetBIOS name, etc.).
        assert_eq!(share_name_of(r"\\NAS\Docs").as_deref(), Some("Docs"));
        assert_eq!(share_name_of(r"\\h\"), None);
        assert_eq!(share_name_of(r"\\h"), None);
        assert_eq!(share_name_of(r"\\\Docs"), None);
        assert_eq!(share_name_of(r"\\h\a\b"), None);
        assert_eq!(share_name_of(r"h\Docs"), None);
        assert_eq!(share_name_of(r"\\サーバー\共有").as_deref(), Some("共有"));
    }

    /// Enumerates the real `\\127.0.0.1`. It depends on the environment (only administrative
    /// shares exist, SMB is disabled, etc.), so it asserts only the shape in the `Ok` case, and
    /// neither `Err` nor the count is made a failure.
    #[test]
    fn server_fs_lists_shares_of_localhost() {
        let fs = ServerShareFileSystem::new();
        let Ok(items) = collect_directory(&fs, Path::new(r"\\127.0.0.1")) else {
            return;
        };
        for item in items {
            assert_eq!(item.file_type, FileType::Directory);
            let s = item.path.to_string_lossy().to_string();
            let tail = s
                .strip_prefix(r"\\127.0.0.1\")
                .unwrap_or_else(|| panic!("wrong prefix: {s}"));
            assert!(!tail.is_empty() && !tail.contains(['\\', '/']), "{s}");
            assert_eq!(item.name, tail);
        }
    }
}
