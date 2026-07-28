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
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use std::path::PathBuf;
use std::sync::Arc;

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
    if let VirtualPath::Physical(p) = &vpath {
        // WSL のディストリビューション共有（`\\wsl.localhost\Ubuntu`）はシェル解決に
        // 掛けない。`SHGetFileInfoW` が 9P マウントを起こしてディストリビューションを
        // 起動してしまうため、レジストリ登録名と同じディストリビューション名を返す（#658）。
        if let Some(distro) = crate::domain::virtual_path::wsl_distro_name(p) {
            return distro;
        }
        if let Some(name) =
            crate::infrastructure::drives_root_filesystem::shell_display_name(&p.to_string_lossy())
        {
            return name;
        }
    }
    let display = vpath.address_bar_path();
    display
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or(display)
}

/// 「ピン留め」セクション（`pinned://`）直下の項目を挿入順で構築する（#657 / #664）。
///
/// ローカルピンの `FileItem.path` は**実体の絶対パス**（ダブルクリック/転送/ロール解決が
/// 通常のローカル項目と同じ経路で動く #657 レビュー）。クラウドピンは round-trip 可能な
/// 正規 URL 文字列を保持する（`to_path_buf()` は GD/Box で ID に潰れて情報を失うため）。
/// 統合疑似 FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。
pub fn build_pinned_children(manager: &Option<Arc<PinnedFolderManager>>) -> Vec<FileItem> {
    let Some(mgr) = manager else {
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
        assert!(build_pinned_children(&None).is_empty());
    }

    #[test]
    fn test_lists_pins_in_insertion_order() {
        let mgr = Arc::new(PinnedFolderManager::new());
        mgr.add("C:\\Users\\foo\\Desktop".to_string());
        mgr.add("gdrive://root".to_string());
        let items = build_pinned_children(&Some(mgr));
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

    /// WSL のディストリビューション共有をピン留めした場合、表示名はシェル解決に掛けず
    /// レジストリ登録名（＝ディストリビューション名）を返すこと（#658 レビュー P1）。
    ///
    /// `shell_display_name` を通すと `SHGetFileInfoW` が 9P マウントを起こし、ピンが 1 件
    /// あるだけで起動時にディストリビューションが立ち上がる。実在しない名前でも同じ経路を
    /// 通るので、シェル解決に落ちていれば末尾セグメント以外は返らない。
    #[test]
    fn test_wsl_pin_display_name_skips_shell_resolution() {
        for (canonical, expected) in [
            (r"file://wsl.localhost/Ubuntu", "Ubuntu"),
            (r"file://wsl.localhost/Ubuntu-24.04", "Ubuntu-24.04"),
            // 未登録の名前でも同じ規則（シェルへ問い合わせない）。
            (r"file://wsl.localhost/NoSuchDistro", "NoSuchDistro"),
        ] {
            assert_eq!(pinned_display_name(canonical), expected, "{canonical}");
        }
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
        let items = build_pinned_children(&Some(mgr));
        assert_eq!(items[0].path, PathBuf::from("C:\\Users\\foo\\Desktop"));
        // クラウドピンは round-trip 可能な正規 URL のまま。
        assert_eq!(items[1].path, PathBuf::from("gdrive://root"));
    }
}
