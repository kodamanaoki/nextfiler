//! シェルの「ネットワーク」フォルダーの列挙結果へ補う、既知の SMB サーバー（#2561）。
//!
//! シェルの探索（ネットワーク探索）が無効・Public プロファイルでは「ネットワーク」は 0 件に
//! なる。保存済みの SMB 接続（smb.json）と、WNet の現在の接続・記憶された接続に出てくる
//! サーバーは既に分かっているので、`\\HOST` の行として補う。
//!
//! **読むだけ。** 既存の接続を張る・切る API（`WNetAddConnection*` / `WNetCancelConnection*`）は
//! 呼ばない。WNet の列挙は接続済み・記憶済みの資源の一覧を返すだけでネットワークへは出ない。

use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::{unc_server_root, unc_share_parts};
use crate::infrastructure::server_share_filesystem::{ENUM_BUFFER_BYTES, EnumHandle};
use crate::infrastructure::smb_connection_repository::SmbConnectionRepository;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    NET_RESOURCE_SCOPE, NETRESOURCEW, RESOURCE_CONNECTED, RESOURCE_REMEMBERED, RESOURCETYPE_ANY,
    WNetEnumResourceW, WNetOpenEnumW,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

/// 既知のサーバー名（保存済み SMB 接続 → WNet の接続中 → 記憶済み）。重複は除かない。
pub fn known_network_hosts() -> Vec<String> {
    let started = Instant::now();
    let mut hosts: Vec<String> = SmbConnectionRepository::new()
        .load_all()
        .into_iter()
        .map(|p| p.host)
        .collect();
    hosts.extend(wnet_servers(RESOURCE_CONNECTED));
    hosts.extend(wnet_servers(RESOURCE_REMEMBERED));
    log::debug!(
        "known_network_hosts: {} hosts in {} ms",
        hosts.len(),
        started.elapsed().as_millis()
    );
    hosts
}

/// `scope` の WNet 資源を列挙し、リモート名からサーバー名を集める。失敗は警告して空。
fn wnet_servers(scope: NET_RESOURCE_SCOPE) -> Vec<String> {
    let mut handle = HANDLE::default();
    // SAFETY: 出力引数 `handle` は有効。NETRESOURCEW は渡さない（ルートからの列挙）。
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

    let mut out = Vec::new();
    // NETRESOURCEW が 8 バイト境界を要求するので u64 のバッファで確保する。
    let mut buffer: Vec<u64> = vec![0; ENUM_BUFFER_BYTES / 8];
    loop {
        let mut count: u32 = u32::MAX;
        let mut size: u32 = (buffer.len() * 8) as u32;
        // SAFETY: `buffer` は `size` バイト以上の有効な書き込み先。
        let result = unsafe {
            WNetEnumResourceW(
                handle.0,
                &mut count,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                &mut size,
            )
        };
        if result == ERROR_NO_MORE_ITEMS {
            break;
        }
        if result == ERROR_MORE_DATA {
            buffer = vec![0; (size as usize).div_ceil(8).max(buffer.len() * 2)];
            continue;
        }
        if result != NO_ERROR {
            log::warn!(
                "known_network_hosts: WNetEnumResourceW(scope={}) failed: {}",
                scope.0,
                result.0
            );
            break;
        }
        // SAFETY: 成功時、`buffer` の先頭に `count` 個の NETRESOURCEW が並ぶ。
        let entries = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr() as *const NETRESOURCEW, count as usize)
        };
        for entry in entries {
            if entry.lpRemoteName.is_null() {
                continue;
            }
            // SAFETY: null でない lpRemoteName は null 終端 UTF-16 で、`buffer` が生きている間有効。
            let remote = unsafe { entry.lpRemoteName.to_string() }.unwrap_or_default();
            if let Some(server) = server_of_remote(&remote) {
                out.push(server);
            }
        }
    }
    out
}

/// WNet の `lpRemoteName`（`\\srv\share` / `\\srv`）からサーバー名を取る。UNC でなければ `None`。
pub(crate) fn server_of_remote(remote: &str) -> Option<String> {
    let path = Path::new(remote);
    if let Some(server) = unc_server_root(path) {
        return Some(server);
    }
    unc_share_parts(path)
        .map(|(server, _)| server)
        .filter(|s| !s.is_empty())
}

/// 既知ホストの綴りを正規化する。`\\HOST` の形になれないものは `None`。
fn normalize_known_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let host = trimmed
        .strip_prefix(r"\\")
        .or_else(|| trimmed.strip_prefix("//"))
        .unwrap_or(trimmed);
    unc_server_root(Path::new(&format!(r"\\{host}")))
}

/// シェルが返した行へ、既知ホストのうち載っていないものを `\\HOST` 行として末尾に足す。
/// シェルの行は順序・内容とも変えない。ホストの比較は大小無視で、先に出た綴りを採る。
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

    #[test]
    fn server_of_remote_extracts_the_server() {
        assert_eq!(server_of_remote(r"\\srv\share").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"\\srv\IPC$").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"\\srv").as_deref(), Some("srv"));
        assert_eq!(server_of_remote(r"C:\x"), None);
        assert_eq!(server_of_remote(""), None);
    }
}
