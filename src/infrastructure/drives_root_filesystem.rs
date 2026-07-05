//! 「ドライブ」セクション（`drives://`）の中身を供給する読み取り専用の疑似 FS。
//!
//! ツリーの「ドライブ」セクション見出しを ListView で開いたとき、ローカルドライブの
//! 一覧を項目として列挙する（#656）。旧「PC」シェルノードの置き換えで、実 FS を持たず
//! ローカル FS の `list_drives()` を束ねる合成ビュー。ツリーのセクション子構築
//! （`build_tree_roots`）と同一ソースから列挙する。
//!
//! 読み取り専用（`as_writable` / `as_compressible` は `None`）。

use crate::domain::error::AppError;
use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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

pub struct DrivesRootFileSystem {
    local_fs: Arc<dyn FileSystem>,
}

impl DrivesRootFileSystem {
    pub fn new(local_fs: Arc<dyn FileSystem>) -> Self {
        Self { local_fs }
    }

    /// ローカルドライブの一覧項目を構築する。名前はボリュームラベル付きシェル表示名。
    /// 未準備ドライブでのダイアログ/ブロック防止は [`with_fail_critical_errors`] に委譲する。
    fn build_children(&self) -> Vec<FileItem> {
        let drives = self.local_fs.list_drives().unwrap_or_default();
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
}

impl FileSystem for DrivesRootFileSystem {
    fn list_directory(
        &self,
        path: &Path,
        sink: &mut dyn ListingSink,
        _cancel: Option<&AtomicBool>,
    ) -> Result<(), AppError> {
        // 自ルート以外は列挙不可。再帰列挙する消費側（転送・外部ドラッグ）が誤って
        // 本 FS で子（C:\ 等）を辿った場合、同じ一覧を返し続けると無限再帰で
        // スタックオーバーフローするため、エラーで確実に止める。
        if path.to_string_lossy() != DRIVES_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        sink.push_batch(self.build_children());
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        path.to_string_lossy() == DRIVES_ROOT_PATH
    }

    /// ドライブ文字順（C:→D:→…）の並びをそのまま表示する（#656）。名前ソートすると
    /// ボリュームラベル（「ローカル ディスク (C:)」等）の文字列順で C/D が逆転するため、
    /// `list_drives()` が返すドライブ文字順を保ち、ツリーのドライブノードと並びを揃える。
    fn preserves_listing_order(&self) -> bool {
        true
    }

    fn list_drives(&self) -> Result<Vec<String>, AppError> {
        Ok(vec![])
    }

    /// タブ名・各種表示で使う名前。アドレスバー表示と揃えてローカライズ名を返す。
    fn get_display_name(&self, _path: &Path) -> Option<String> {
        Some(crate::fl!("tree-section-drives"))
    }

    fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
        // 自ルート以外は本 FS の管轄外（list_directory と同じガード）。
        if path.to_string_lossy() != DRIVES_ROOT_PATH {
            return Err(AppError::PathNotFound(path.to_string_lossy().to_string()));
        }
        Ok(FileItem::new(
            crate::fl!("tree-section-drives"),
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
    use crate::tests::mocks::MockFileSystem;

    #[test]
    fn test_lists_local_drives() {
        // MockFileSystem::list_drives は固定で ["C:\\"] を返す。
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let fs = DrivesRootFileSystem::new(local);
        let items = fs.build_children();
        assert_eq!(items.len(), 1);
        // 名前はシェル表示名（環境依存: 「ローカル ディスク (C:)」等）。取得不能時は
        // 生ドライブ文字列へフォールバックするため、いずれにせよ空にはならない。
        assert!(!items[0].name.is_empty());
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
        assert_eq!(items[0].path, PathBuf::from("C:\\"));
    }
}
