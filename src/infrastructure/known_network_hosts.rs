//! The known SMB servers added to the enumeration result of the shell's "Network" folder (#2561).
//!
//! When the shell's discovery (network discovery) is disabled, or on the Public profile, "Network"
//! has 0 items. The servers that appear in the saved SMB connections (smb.json) and in the current
//! and remembered connections of WNet are already known, so they are added as `\\HOST` rows.
//!
//! The APIs that establish or drop an existing connection (`WNetAddConnection*` /
//! `WNetCancelConnection*`) are not called. The WNet enumeration only returns the list of connected
//! and remembered resources and does not go out to the network. smb.json is read by
//! [`SmbConnectionRepository::load_all`], so in an environment that has only the old format
//! (`smb_connections.json`), a write that migrates to the new format happens on that first call
//! only (the same as when the SMB connection dialog is opened).
//!
//! Only the resources of the SMB (LanMan) provider are taken from WNet. The resources of other
//! providers, such as WebDAV (`\\host@SSL\…`) and Remote Desktop (`\\tsclient\…`), also have the
//! shape of a server name, but `ServerShareFileSystem`, which opens `\\HOST`, enumerates SMB
//! shares, so listing them would not open.

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::{unc_server_root, unc_share_parts};
use crate::infrastructure::server_share_filesystem::{
    EnumHandle, EnumStop, WNetEntry, read_all_entries,
};
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::Win32::Foundation::{HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    NET_RESOURCE_SCOPE, RESOURCE_CONNECTED, RESOURCE_REMEMBERED, RESOURCETYPE_ANY,
    WNetGetProviderNameW, WNetOpenEnumW,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::core::PWSTR;

/// `WNNC_NET_LANMAN` (Microsoft Windows Network = the provider type of SMB. `winnetwk.h`).
const WNNC_NET_LANMAN: u32 = 0x0002_0000;

/// The known server names (saved SMB connections → connected in WNet → remembered). Duplicates
/// are not removed.
pub fn known_network_hosts() -> Vec<String> {
    let started = Instant::now();
    let mut hosts: Vec<String> = SmbConnectionRepository::new()
        .load_all()
        .into_iter()
        .map(|p| p.host)
        .collect();
    let smb_provider = smb_provider_name();
    for scope in [RESOURCE_CONNECTED, RESOURCE_REMEMBERED] {
        hosts.extend(smb_servers_of(
            &wnet_entries(scope),
            smb_provider.as_deref(),
        ));
    }
    log::debug!(
        "known_network_hosts: {} hosts in {} ms",
        hosts.len(),
        started.elapsed().as_millis()
    );
    hosts
}

/// The name of the SMB (LanMan) provider (checked against `lpProvider`; it is a display name that
/// can change with the OS language, so it is not held as a constant). `None` if it cannot be
/// obtained (a warning has been logged).
fn smb_provider_name() -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` is a write destination for `len` characters.
    let result =
        unsafe { WNetGetProviderNameW(WNNC_NET_LANMAN, PWSTR(buffer.as_mut_ptr()), &mut len) };
    if result != NO_ERROR {
        log::warn!(
            "known_network_hosts: WNetGetProviderNameW(LANMAN) failed: {}",
            result.0
        );
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// Collects the server names from the WNet resources that belong to the SMB provider. When
/// `smb_provider` is `None` (the name could not be obtained), it takes nothing rather than mixing
/// in other providers.
fn smb_servers_of(entries: &[WNetEntry], smb_provider: Option<&str>) -> Vec<String> {
    let Some(smb_provider) = smb_provider else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|e| {
            e.provider
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(smb_provider))
        })
        .filter_map(|e| server_of_remote(&e.remote))
        .collect()
}

/// Enumerates the WNet resources of `scope`. A failure logs a warning and gives empty.
fn wnet_entries(scope: NET_RESOURCE_SCOPE) -> Vec<WNetEntry> {
    let mut handle = HANDLE::default();
    // SAFETY: the output argument `handle` is valid. No NETRESOURCEW is passed (enumeration from
    // the root).
    let opened = unsafe {
        WNetOpenEnumW(
            scope,
            RESOURCETYPE_ANY,
            Default::default(),
            None,
            &mut handle,
        )
    };
    if opened != NO_ERROR {
        log::warn!(
            "known_network_hosts: WNetOpenEnumW(scope={}) failed: {}",
            scope.0,
            opened.0
        );
        return Vec::new();
    }
    let handle = EnumHandle(handle);
    match read_all_entries(&handle, None) {
        Ok(entries) => entries,
        Err(EnumStop::Failed(code)) => {
            log::warn!(
                "known_network_hosts: WNetEnumResourceW(scope={}) failed: {}",
                scope.0,
                code.0
            );
            Vec::new()
        }
        // No abort flag is passed, so this does not occur.
        Err(EnumStop::Cancelled) => Vec::new(),
    }
}

/// Takes the server name from the `lpRemoteName` of WNet (`\\srv\share` / `\\srv`). `None` if it is
/// not UNC.
pub(crate) fn server_of_remote(remote: &str) -> Option<String> {
    let path = Path::new(remote);
    if let Some(server) = unc_server_root(path) {
        return Some(server);
    }
    unc_share_parts(path)
        .map(|(server, _)| server)
        .filter(|s| !s.is_empty())
}

/// Normalizes the spelling of a known host. `None` for one that cannot take the form `\\HOST`.
fn normalize_known_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let host = trimmed
        .strip_prefix(r"\\")
        .or_else(|| trimmed.strip_prefix("//"))
        .unwrap_or(trimmed);
    unc_server_root(Path::new(&format!(r"\\{host}")))
}

/// Appends, to the rows the shell returned, the known hosts that are not listed there as `\\HOST`
/// rows at the end. The shell's rows are changed in neither order nor content. Hosts are compared
/// ignoring case, and the spelling that came first is kept.
pub fn merge_network_hosts(shell_items: Vec<FileItem>, known: &[String]) -> Vec<FileItem> {
    let mut seen: std::collections::HashSet<String> = shell_items
        .iter()
        .filter_map(|item| unc_server_root(&item.path))
        .map(|h| h.to_lowercase())
        .collect();
    let mut items = shell_items;
    for raw in known {
        let Some(host) = normalize_known_host(raw) else {
            continue;
        };
        if !seen.insert(host.to_lowercase()) {
            continue;
        }
        items.push(FileItem::new(
            host.clone(),
            PathBuf::from(format!(r"\\{host}")),
            FileType::Directory,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        ));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell_row(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            FILE_ATTRIBUTE_DIRECTORY.0,
        )
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn merge_network_hosts_appends_known_hosts_missing_from_shell() {
        let merged = merge_network_hosts(Vec::new(), &strings(&["nas", "srv"]));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "nas");
        assert_eq!(merged[0].path, PathBuf::from(r"\\nas"));
        assert_eq!(merged[1].name, "srv");
        assert_eq!(merged[1].path, PathBuf::from(r"\\srv"));
        assert!(merged.iter().all(|i| i.file_type == FileType::Directory));
    }

    #[test]
    fn merge_network_hosts_prefers_shell_spelling_ignoring_case() {
        let shell = vec![
            shell_row("Media", "::{AAAAAAAA-0000-0000-0000-000000000000}"),
            shell_row("NAS", r"\\NAS"),
        ];
        let merged = merge_network_hosts(shell, &strings(&["nas"]));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "Media");
        assert_eq!(merged[1].path, PathBuf::from(r"\\NAS"));
    }

    #[test]
    fn merge_network_hosts_dedupes_known_hosts_among_themselves() {
        let merged = merge_network_hosts(Vec::new(), &strings(&["nas", "NAS", r"\\nas", " nas "]));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "nas");
    }

    #[test]
    fn merge_network_hosts_drops_malformed_hosts() {
        let merged =
            merge_network_hosts(Vec::new(), &strings(&["", r"a\b", "a/b", "?", ".", "  "]));
        assert!(
            merged.is_empty(),
            "{:?}",
            merged.iter().map(|i| &i.path).collect::<Vec<_>>()
        );
    }

    fn entry(remote: &str, provider: Option<&str>) -> WNetEntry {
        WNetEntry {
            remote: remote.to_string(),
            provider: provider.map(str::to_string),
        }
    }

    #[test]
    fn smb_servers_of_keeps_only_the_smb_provider() {
        let entries = vec![
            entry(r"\\nas\share", Some("Microsoft Windows Network")),
            entry(r"\\dav@SSL\DavWWWRoot", Some("Web Client Network")),
            entry(r"\\tsclient\C", Some("Microsoft Terminal Services")),
            entry(r"\\other\x", None),
            entry(r"\\srv\IPC$", Some("microsoft windows network")),
        ];
        assert_eq!(
            smb_servers_of(&entries, Some("Microsoft Windows Network")),
            strings(&["nas", "srv"])
        );
    }

    #[test]
    fn smb_servers_of_takes_nothing_without_the_provider_name() {
        let entries = vec![entry(r"\\nas\share", Some("Microsoft Windows Network"))];
        assert!(smb_servers_of(&entries, None).is_empty());
    }

    /// Whether, with the WNet of a real machine, the SMB provider name can be obtained and checked
    /// against the `lpProvider` of the actual resources (if the name is mistaken, the supplement
    /// silently gives 0 items). For manual runs.
    #[test]
    #[ignore]
    fn live_smb_provider_name_matches_connected_entries() {
        let provider = smb_provider_name();
        let entries = wnet_entries(RESOURCE_CONNECTED);
        for e in &entries {
            eprintln!("LIVE remote={} provider={:?}", e.remote, e.provider);
        }
        eprintln!(
            "LIVE smb_provider={provider:?} smb_servers={}",
            smb_servers_of(&entries, provider.as_deref()).len()
        );
    }

    #[test]
    fn server_of_remote_extracts_the_server() {
        assert_eq!(server_of_remote(r"\\srv\share").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"\\srv\IPC$").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"\\srv").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"C:\x"), None);
        assert_eq!(server_of_remote(""), None);
    }
}
