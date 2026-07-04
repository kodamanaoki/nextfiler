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

/// ドライブのシェル表示名（例: 「ローカル ディスク (C:)」）を取得する。
/// 旧「PC」ノードのシェル列挙と同じボリュームラベル付き表示にするため（#656）。
/// 取得できない場合は None（呼び出し側で生ドライブ文字列へフォールバック）。
fn drive_display_name(drive: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW};
    use windows::core::PCWSTR;
    unsafe {
        let path_hstring = windows::core::HSTRING::from(drive);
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

pub struct DrivesRootFileSystem {
    local_fs: Arc<dyn FileSystem>,
}

impl DrivesRootFileSystem {
    pub fn new(local_fs: Arc<dyn FileSystem>) -> Self {
        Self { local_fs }
    }

    /// ローカルドライブの一覧項目を構築する。名前はボリュームラベル付きシェル表示名。
    fn build_children(&self) -> Vec<FileItem> {
        use windows::Win32::System::Diagnostics::Debug::{
            SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE,
        };
        let drives = self.local_fs.list_drives().unwrap_or_default();
        // 未準備のリムーバブル/リモートドライブ（メディア無し USB・CD、切断された
        // マップドライブ）で drive_display_name が「ディスクを挿入してください」ダイアログを
        // 出したり長時間ブロックしないよう、このスレッドのエラーモードを一時的に
        // FAILCRITICALERRORS にする（未準備アクセスは即エラーで返る）。列挙後に元へ戻す。
        let mut prev = THREAD_ERROR_MODE::default();
        let restored =
            unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut prev)).is_ok() };
        let items: Vec<FileItem> = drives
            .into_iter()
            .map(|d| {
                let name = drive_display_name(&d).unwrap_or_else(|| d.clone());
                FileItem::new(name, PathBuf::from(d), FileType::Directory, 0, None, 0)
            })
            .collect();
        if restored {
            unsafe {
                let _ = SetThreadErrorMode(prev, None);
            }
        }
        items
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
