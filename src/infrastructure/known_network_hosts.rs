//! シェルの「ネットワーク」フォルダーの列挙結果へ補う、既知の SMB サーバー（#2561）。
//!
//! シェルの探索（ネットワーク探索）が無効・Public プロファイルでは「ネットワーク」は 0 件に
//! なる。保存済みの SMB 接続（smb.json）と、WNet の現在の接続・記憶された接続に出てくる
//! サーバーは既に分かっているので、`\\HOST` の行として補う。
//!
//! 既存の接続を張る・切る API（`WNetAddConnection*` / `WNetCancelConnection*`）は呼ばない。
//! WNet の列挙は接続済み・記憶済みの資源の一覧を返すだけでネットワークへは出ない。smb.json は
//! [`SmbConnectionRepository::load_all`] で読むので、旧形式（`smb_connections.json`）しか無い環境では
//! その初回だけ新形式への移行の書き込みが起きる（SMB 接続ダイアログを開いたときと同じ）。
//!
//! WNet の資源は SMB（LanMan）プロバイダーのものだけを採る。WebDAV（`\\host@SSL\…`）や
//! リモートデスクトップ（`\\tsclient\…`）等の他プロバイダーの資源もサーバー名の形をしているが、
//! `\\HOST` を開く `ServerShareFileSystem` は SMB の共有を列挙するので、並べても開けない。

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

/// `WNNC_NET_LANMAN`（Microsoft Windows Network＝SMB のプロバイダー種別。`winnetwk.h`）。
const WNNC_NET_LANMAN: u32 = 0x0002_0000;

/// 既知のサーバー名（保存済み SMB 接続 → WNet の接続中 → 記憶済み）。重複は除かない。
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

/// SMB（LanMan）プロバイダーの名前（`lpProvider` と照合する。表示名なので OS の言語で変わりうる
/// から定数で持たない）。取れなければ `None`（警告済み）。
fn smb_provider_name() -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut len = buffer.len() as u32;
    // SAFETY: `buffer` は `len` 文字分の書き込み先。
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

/// WNet の資源のうち SMB プロバイダーのものからサーバー名を集める。`smb_provider` が `None`
/// （名前を取れなかった）なら、他プロバイダーを混ぜるより何も採らない方を選ぶ。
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

/// `scope` の WNet 資源を列挙する。失敗は警告して空。
fn wnet_entries(scope: NET_RESOURCE_SCOPE) -> Vec<WNetEntry> {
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
        // 中断フラグを渡していないので来ない。
        Err(EnumStop::Cancelled) => Vec::new(),
    }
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

    /// 実機の WNet で、SMB プロバイダー名が取れて実際の資源の `lpProvider` と照合できるか
    /// （名前を取り違えると補完が黙って 0 件になる）。手動実行用。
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
