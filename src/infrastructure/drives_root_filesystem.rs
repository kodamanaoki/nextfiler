//! 「ドライブ」セクション（`drives://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「ドライブ」セクション見出しを ListView で開いたとき、ローカルドライブの
//! 一覧を項目として列挙する（#656）。旧「PC」シェルノードの置き換えで、実 FS を持たず
//! ローカル FS の `list_drives()` を束ねる合成ビュー。ツリーのセクション子構築
//! （`build_tree_roots`）と同一ソースから列挙する。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::file_system::{FileItem, FileSystem, FileType};
use std::path::PathBuf;
use std::sync::Arc;

/// `drives://` 疑似パス本体。
pub const DRIVES_ROOT_PATH: &str = "drives://";

/// パスの Explorer 表示名（`SHGFI_DISPLAYNAME`）を取得する。
/// ドライブはボリュームラベル付き（例: 「ローカル ディスク (C:)」#656）、特殊フォルダーは
/// `desktop.ini` 準拠のローカライズ名（「デスクトップ」等 #657）を返す。
/// 取得できない場合は None（呼び出し側で生パス文字列等へフォールバック）。
///
/// 実パスへアクセスするため、未準備メディア・切断ドライブでブロックし得る呼び出し元は
/// [`with_fail_critical_errors`] で包むこと。
pub(crate) fn shell_display_name(path: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW};
    use windows::core::PCWSTR;
    unsafe {
        let path_hstring = windows::core::HSTRING::from(path);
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

/// このスレッドのエラーモードを一時的に `SEM_FAILCRITICALERRORS` にして `f` を実行する。
/// 未準備のリムーバブル/リモートドライブ（メディア無し USB・CD、切断されたマップドライブ）
/// へのシェル API アクセスが「ディスクを挿入してください」ダイアログを出したり長時間
/// ブロックしないようにする（未準備アクセスは即エラーで返る）。実行後に元へ戻す。
pub(crate) fn with_fail_critical_errors<T>(f: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE,
    };
    let mut prev = THREAD_ERROR_MODE::default();
    let restored = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut prev)).is_ok() };
    let result = f();
    if restored {
        unsafe {
            let _ = SetThreadErrorMode(prev, None);
        }
    }
    result
}

/// 「ドライブ」セクション（`drives://`）直下の項目を構築する（#656 / #664）。
///
/// ローカルドライブ一覧をボリュームラベル付きシェル表示名で列挙する。名前は
/// `list_drives()` が返すドライブ文字順を保ち、未準備ドライブでのダイアログ/ブロック
/// 防止は [`with_fail_critical_errors`] に委譲する。統合疑似 FS
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem) へ
/// クロージャで注入される。
pub fn build_drives_children(local_fs: &Arc<dyn FileSystem>) -> Vec<FileItem> {
    let drives = local_fs.list_drives().unwrap_or_default();
    with_fail_critical_errors(|| {
        drives
            .into_iter()
            .map(|d| {
                let name = shell_display_name(&d).unwrap_or_else(|| d.clone());
                FileItem::new(name, PathBuf::from(d), FileType::Directory, 0, None, 0)
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mocks::MockFileSystem;

    fn local_with_drives(drives: Vec<&str>) -> Arc<MockFileSystem> {
        Arc::new(MockFileSystem::new(vec!["C:\\"]).with_drives(drives))
    }

    fn paths(items: &[FileItem]) -> Vec<PathBuf> {
        items.iter().map(|i| i.path.clone()).collect()
    }

    #[test]
    fn test_lists_local_drives() {
        // MockFileSystem::list_drives は既定で ["C:\\"] を返す。
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let items = build_drives_children(&local);
        assert_eq!(items.len(), 1);
        // 名前はシェル表示名（環境依存: 「ローカル ディスク (C:)」等）。取得不能時は
        // 生ドライブ文字列へフォールバックするため、いずれにせよ空にはならない。
        assert!(!items[0].name.is_empty());
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
        assert_eq!(items[0].path, PathBuf::from("C:\\"));
    }

    /// 複数台のとき、`list_drives()` が返したドライブ文字順をそのまま保つこと。
    /// セクションは名前ソートしない（`preserves_listing_order`）ので、ここで並べ替えたり
    /// 取りこぼしたりすると DriveBar と一覧の並びが食い違う。
    #[test]
    fn test_lists_every_drive_in_source_order() {
        let local: Arc<dyn FileSystem> = local_with_drives(vec!["C:\\", "D:\\", "Z:\\"]);
        let items = build_drives_children(&local);
        assert_eq!(
            paths(&items),
            vec![
                PathBuf::from("C:\\"),
                PathBuf::from("D:\\"),
                PathBuf::from("Z:\\")
            ]
        );
    }

    /// 項目のメタデータは疑似ディレクトリとして固定（サイズ 0・更新日時なし・属性 0）。
    /// 表示名は環境依存だが、シェル解決に失敗しても生ドライブ文字列へ落ちるので空にならない。
    #[test]
    fn test_items_are_directories_without_metadata() {
        let local: Arc<dyn FileSystem> = local_with_drives(vec!["C:\\", "D:\\"]);
        for item in build_drives_children(&local) {
            assert_eq!(item.file_type, FileType::Directory, "{:?}", item.path);
            assert_eq!(item.size, 0, "{:?}", item.path);
            assert!(item.last_modified.is_none(), "{:?}", item.path);
            assert_eq!(item.attributes, 0, "{:?}", item.path);
            assert!(!item.name.is_empty(), "{:?}", item.path);
        }
    }

    /// ドライブが 1 台も無ければ空（セクション見出しは出るが中身は 0 件）。
    #[test]
    fn test_no_drives_lists_nothing() {
        let local: Arc<dyn FileSystem> = local_with_drives(vec![]);
        assert!(build_drives_children(&local).is_empty());
    }

    /// `list_drives()` が失敗しても空一覧で返すこと（`unwrap_or_default`）。ここで
    /// panic やエラー伝播に変わると、セクションを開いただけでナビゲーションが落ちる。
    #[test]
    fn test_list_drives_error_lists_nothing() {
        let mock = local_with_drives(vec!["C:\\", "D:\\"]);
        mock.set_should_fail(true);
        let local: Arc<dyn FileSystem> = mock;
        assert!(build_drives_children(&local).is_empty());
    }
}
