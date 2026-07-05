//! 「ピン留め」セクション（`pinned://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「ピン留め」セクション見出しを ListView で開いたとき、ユーザーがピン留めした
//! フォルダー（#657）を項目として列挙する。実 FS を持たない合成ビューで、ツリーのセクション
//! 子構築（`build_tree_roots`）と同一ソース（[`PinnedFolderManager`]）から列挙する。
//!
//! ピンは `VirtualPath` の正規 URL 文字列で保持されるため、ローカルもクラウドも同列に扱える。
//! 各項目の `FileItem.path` はその正規 URL 文字列そのもので、ListView で開いたときに
//! `VirtualPath::from_string` で実体パスへ復元してナビゲートする（`listview_notify_handler`）。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::application::pinned_folder_manager::PinnedFolderManager;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use crate::domain::virtual_path::VirtualPath;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// `pinned://` 疑似パス本体。
pub const PINNED_ROOT_PATH: &str = "pinned://";

/// 初回起動時に seed する既定ピンの正規 URL 一覧（デスクトップ / ダウンロード / ドキュメント）。
///
/// `SHGetKnownFolderPath` で実体パスを解決し、`VirtualPath` の正規 URL 文字列
/// （`file://…`）で返す（保存・round-trip の形式をユーザーピンと統一する）。取得できなかった
/// フォルダーはスキップする。Explorer のクイックアクセスとは非連動の独自既定（#657）。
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

/// ピン 1 件（正規 URL）の表示名を決める。
///
/// ローカル実フォルダーは **シェル表示名**（Explorer と同じ表示。`desktop.ini` 由来の
/// ローカライズ名「デスクトップ」「ダウンロード」等を含む）を優先する。取得できない
/// （非ローカル or 解決不能）場合は正規 URL の末尾セグメントにフォールバックする。
pub fn pinned_display_name(path: &str) -> String {
    let vpath = VirtualPath::from_string(path);
    if let VirtualPath::Physical(p) = &vpath
        && let Some(name) = shell_display_name(p)
    {
        return name;
    }
    let display = vpath.address_bar_path();
    display
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or(display)
}

/// ローカルパスの Explorer 表示名（`SHGFI_DISPLAYNAME`）を取得する。特殊フォルダーは
/// `desktop.ini` 準拠のローカライズ名（「デスクトップ」等）を返す。取得不能／非実在は `None`。
fn shell_display_name(path: &std::path::Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW};
    use windows::core::PCWSTR;
    unsafe {
        let path_hstring = windows::core::HSTRING::from(path.as_os_str());
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let result = SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        );
        if result == 0 {
            return None;
        }
        let len = shfi
            .szDisplayName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(shfi.szDisplayName.len());
        let name = String::from_utf16_lossy(&shfi.szDisplayName[..len]);
        if name.is_empty() { None } else { Some(name) }
    }
}

pub struct PinnedRootFileSystem {
    manager: Option<Arc<PinnedFolderManager>>,
}

impl PinnedRootFileSystem {
    pub fn new(manager: Option<Arc<PinnedFolderManager>>) -> Self {
        Self { manager }
    }

    /// ピン一覧項目を挿入順で構築する。`FileItem.path` は正規 URL 文字列。
    fn build_children(&self) -> Vec<FileItem> {
        let Some(mgr) = &self.manager else {
            return Vec::new();
        };
        mgr.get()
            .iter()
            .map(|path| {
                FileItem::new(
                    pinned_display_name(path),
                    PathBuf::from(path),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect()
    }
}

impl FileSystem for PinnedRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 自ルート以外は列挙不可。再帰列挙する消費側（転送・外部ドラッグ）が誤って
        // 本 FS で子（ピンの実体パス）を辿った場合、同じ一覧を返し続けると無限再帰で
        // スタックオーバーフローするため、エラーで確実に止める（drives:// / cloud:// と同じ）。
        if path.to_string_lossy() != PINNED_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == PINNED_ROOT_PATH
    }

    /// ピンの並びは挿入順（＝ツリーのピンノードの並び）を保つ。名前ソートしない。
    fn preserves_listing_order(&self) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示と揃えてローカライズ名を返す。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some(crate::fl!("tree-section-pinned"))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        if path.to_string_lossy() != PINNED_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            crate::fl!("tree-section-pinned"),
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

    fn paths(items: &[FileItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| i.path.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn test_no_manager_lists_nothing() {
        let fs = PinnedRootFileSystem::new(None);
        assert!(fs.build_children().is_empty());
    }

    #[test]
    fn test_lists_pins_in_insertion_order() {
        let mgr = Arc::new(PinnedFolderManager::new());
        mgr.add("C:\\Users\\foo\\Desktop".to_string());
        mgr.add("gdrive://root".to_string());
        let fs = PinnedRootFileSystem::new(Some(mgr));
        let items = fs.build_children();
        assert_eq!(
            paths(&items),
            vec!["C:\\Users\\foo\\Desktop", "gdrive://root"]
        );
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
    }

    #[test]
    fn test_display_name_falls_back_to_last_segment_for_cloud() {
        // 非ローカル（クラウド）はシェル表示名を持たないため末尾セグメント。
        assert_eq!(pinned_display_name("gdrive://root"), "Google Drive");
        // 実在しないローカルパスはシェル解決に失敗し末尾セグメントへフォールバック。
        assert_eq!(
            pinned_display_name("file://C:/no/such/dir/MyFolder"),
            "MyFolder"
        );
    }

    #[test]
    fn test_non_root_path_is_error() {
        let fs = PinnedRootFileSystem::new(Some(Arc::new(PinnedFolderManager::new())));
        assert!(!fs.exists(Path::new("C:\\somewhere")));
        assert!(fs.get_item(Path::new("C:\\somewhere")).is_err());
    }
}
