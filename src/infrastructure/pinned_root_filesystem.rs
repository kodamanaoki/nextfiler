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
///
/// シェル表示名は実パスへアクセスするため、切断ドライブ等でブロックし得る呼び出し元は
/// [`drives_root_filesystem::with_fail_critical_errors`](crate::infrastructure::drives_root_filesystem::with_fail_critical_errors)
/// で包むこと。
pub fn pinned_display_name(path: &str) -> String {
    let vpath = VirtualPath::from_string(path);
    if let VirtualPath::Physical(p) = &vpath
        && let Some(name) =
            crate::infrastructure::drives_root_filesystem::shell_display_name(&p.to_string_lossy())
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

pub struct PinnedRootFileSystem {
    manager: Option<Arc<PinnedFolderManager>>,
}

impl PinnedRootFileSystem {
    pub fn new(manager: Option<Arc<PinnedFolderManager>>) -> Self {
        Self { manager }
    }

    /// ピン一覧項目を挿入順で構築する。
    ///
    /// ローカルピンの `FileItem.path` は**実体の絶対パス**（ダブルクリック/転送/ロール解決が
    /// 通常のローカル項目と同じ経路で動く #657 レビュー）。クラウドピンは round-trip 可能な
    /// 正規 URL 文字列を保持する（`to_path_buf()` は GD/Box で ID に潰れて情報を失うため）。
    fn build_children(&self) -> Vec<FileItem> {
        let Some(mgr) = &self.manager else {
            return Vec::new();
        };
        // シェル表示名の解決が未準備/切断ドライブでダイアログやブロックにならないようにする。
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
    fn test_local_pin_item_path_is_native() {
        // 正規 URL（file://）で保存されたローカルピンの item.path は実体の絶対パスになる
        // （通常のローカル項目と同じ経路でナビ/転送/ロール解決させるため #657）。
        let mgr = Arc::new(PinnedFolderManager::new());
        // 正規形（to_canonical_url が生成する形）で保存されたピン。
        let canonical =
            VirtualPath::Physical(PathBuf::from("C:\\Users\\foo\\Desktop")).to_canonical_url();
        mgr.add(canonical);
        mgr.add("gdrive://root".to_string());
        let fs = PinnedRootFileSystem::new(Some(mgr));
        let items = fs.build_children();
        assert_eq!(items[0].path, PathBuf::from("C:\\Users\\foo\\Desktop"));
        // クラウドピンは round-trip 可能な正規 URL のまま。
        assert_eq!(items[1].path, PathBuf::from("gdrive://root"));
    }

    #[test]
    fn test_non_root_path_is_error() {
        let fs = PinnedRootFileSystem::new(Some(Arc::new(PinnedFolderManager::new())));
        assert!(!fs.exists(Path::new("C:\\somewhere")));
        assert!(fs.get_item(Path::new("C:\\somewhere")).is_err());
    }
}
