//! サーバー直下（`\\HOST`）の共有一覧を供給する読み取り専用の疑似 FS（#1489）。
//!
//! ツリー末尾のシェル「ネットワーク」ノードの子は `\\HOST`（共有を持たないサーバー）で、
//! これをローカル FS の `FindFirstFileW("\\HOST\*")` へ落としても共有は列挙できない。
//! 本 FS は `\\HOST` **ちょうど**だけを受け持ち、`WNetOpenEnumW` / `WNetEnumResourceW` で
//! ディスク共有（`\\HOST\share`）を列挙して `FileType::Directory` の項目として返す。
//! 各項目の `path` は UNC 実パスなので、共有の中は既存のローカル FS（UNC 対応）へ乗る。
//!
//! ## 実測値と列挙方法の選択
//!
//! - 既知の NAS に対して 8ms でディスク共有だけを返した（`IPC$` 等の管理共有は出ない）。
//! - 存在しないホストは Open が **2.7 秒**後に 1707（`RPC_S_INVALID_NET_ADDR`）で失敗する。
//! - `NetServerEnum` / WNet でワークグループ配下のサーバーを辿る方法は SMB1 ブラウザーサービス
//!   に依存し、現在の Windows では 6118（`ERROR_NO_BROWSER_SERVERS_FOUND`）が **9.9 秒**
//!   かかって返る。使わない（サーバー一覧の入口は本 FS の守備範囲外）。
//!
//! **UI スレッドで呼ばない。** 不明ホストで数秒、NAS の状態次第ではそれ以上ブロックしうる。
//! 一覧もツリー展開もジョブ（背景スレッド）から呼ぶ前提で、呼び出し側が守る。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は既定の `None`）。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::unc_server_root;
use crate::infrastructure::smb_filesystem::connection::map_wnet_error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    NETRESOURCEW, RESOURCE_GLOBALNET, RESOURCETYPE_DISK, RESOURCEUSAGE_CONTAINER, WNetCloseEnum,
    WNetEnumResourceW, WNetOpenEnumW,
};
use windows::core::PWSTR;

/// 1 回の `WNetEnumResourceW` に渡すバッファ（16 KiB 程度で数十件分。足りなければ
/// `ERROR_MORE_DATA` で必要量が返るので広げて再試行する）。
pub(crate) const ENUM_BUFFER_BYTES: usize = 16 * 1024;

/// `\\HOST` 直下の共有一覧 FS。
#[derive(Debug, Default, Clone, Copy)]
pub struct ServerShareFileSystem;

impl ServerShareFileSystem {
    pub fn new() -> Self {
        Self
    }
}

/// `WNetCloseEnum` を確実に呼ぶ（既知サーバーの列挙 #2561 と共用）。
pub(crate) struct EnumHandle(pub(crate) HANDLE);

impl Drop for EnumHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = WNetCloseEnum(self.0);
        }
    }
}

/// 列挙した `lpRemoteName`（`\\HOST\share`）から共有名を取り出す。`\\` で始まらない・ホストか
/// 共有名が空・共有名が区切りを含む（配下の階層）ものは `None`。
///
/// ホスト部は照合しない。WNet が入力と違う綴り（大小違い・FQDN を NetBIOS 名へ寄せた形）で
/// 返すと、照合した場合は全行が捨てられて「空」と見分けがつかなくなる。列挙したのは入力の
/// ホストなので、行の場所は呼び出し側が入力のホストで組み立てる。
fn share_name_of(remote_name: &str) -> Option<String> {
    let rest = remote_name.strip_prefix(r"\\")?;
    let (host, share) = rest.split_once('\\')?;
    (!host.is_empty() && !share.is_empty() && !share.contains(['\\', '/']))
        .then(|| share.to_string())
}

/// `\\host` の共有（ディスク）を WNet で列挙して、名前の昇順（大小無視）で返す。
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

    let mut items: Vec<FileItem> = Vec::new();
    // NETRESOURCEW が 8 バイト境界を要求するので u64 のバッファで確保する。
    let mut buffer: Vec<u64> = vec![0; ENUM_BUFFER_BYTES / 8];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(AppError::OperationCancelled);
        }
        let mut count: u32 = u32::MAX;
        let mut size: u32 = (buffer.len() * 8) as u32;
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
            // `size` に必要量が返る。広げてやり直す（取りこぼさない）。
            buffer = vec![0; (size as usize).div_ceil(8).max(buffer.len() * 2)];
            continue;
        }
        if result != NO_ERROR {
            return Err(map_wnet_error(result, &server));
        }
        let entries = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr() as *const NETRESOURCEW, count as usize)
        };
        for entry in entries {
            if entry.lpRemoteName.is_null() {
                continue;
            }
            let remote = unsafe { entry.lpRemoteName.to_string() }.unwrap_or_default();
            let Some(share) = share_name_of(&remote) else {
                continue;
            };
            items.push(FileItem::new(
                share.clone(),
                PathBuf::from(format!(r"\\{host}\{share}")),
                FileType::Directory,
                0,
                None,
                0,
            ));
        }
    }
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
        // 自ルート（`\\HOST`）以外は列挙不可。再帰列挙する消費側が子（`\\HOST\share`）を
        // 本 FS で辿ったときに同じ一覧を返し続けると無限再帰になるため、エラーで止める。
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

    /// タブ名などの表示名はホスト名。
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

    /// 自ルート（`\\HOST`）以外は列挙・存在判定・`get_item` の 3 経路すべてを弾くこと。
    /// ここが緩むと、再帰列挙する消費側が共有（`\\h\s`）を本 FS で辿って無限再帰になる。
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
        // ホスト部の綴りが入力と違っても（FQDN → NetBIOS 名など）捨てない。
        assert_eq!(share_name_of(r"\\NAS\Docs").as_deref(), Some("Docs"));
        assert_eq!(share_name_of(r"\\h\"), None);
        assert_eq!(share_name_of(r"\\h"), None);
        assert_eq!(share_name_of(r"\\\Docs"), None);
        assert_eq!(share_name_of(r"\\h\a\b"), None);
        assert_eq!(share_name_of(r"h\Docs"), None);
        assert_eq!(share_name_of(r"\\サーバー\共有").as_deref(), Some("共有"));
    }

    /// 実 `\\127.0.0.1` を列挙する。環境依存（管理共有しか無い・SMB が無効など）なので、
    /// `Ok` のときの形だけを主張し、`Err` や件数は失敗にしない。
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
                .unwrap_or_else(|| panic!("接頭が違う: {s}"));
            assert!(!tail.is_empty() && !tail.contains(['\\', '/']), "{s}");
            assert_eq!(item.name, tail);
        }
    }
}
