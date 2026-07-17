//! システムイメージリストのアイコン索引を Win32 シェル API から解決する。
//!
//! `SHGetFileInfoW` / `SHParseDisplayName` を用いてファイル・仮想パスの `iIcon`
//! （システムイメージリストのインデックス）を返す。UI 部品は持たず OS 機能への
//! 接続のみを担うため presentation ではなく infrastructure に置く。可視範囲ロール
//! 解決の具体実装 [`DefaultRoleResolver`] も、application の [`RoleResolver`] trait を
//! 実装する Win32 バックエンドとして同居させる。

use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::error::AppError;
use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_PIDL, SHGFI_SMALLICON, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHParseDisplayName,
};
use windows::core::PCWSTR;

/// クラウド FS (SharePoint/OneDrive) など実ファイルが存在しない場合のアイコン取得。
///
/// `SHGFI_USEFILEATTRIBUTES` フラグにより、ファイルシステムへのアクセスなしに
/// ファイル名の拡張子とファイル属性だけからシステムイメージリストのインデックスを返す。
pub fn get_file_icon_index_virtual(file_type: &FileType, name: &str) -> i32 {
    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;

        let (path_hstring, attr) = if file_type.is_dir() {
            (
                windows::core::HSTRING::from("folder"),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_DIRECTORY.0),
            )
        } else {
            (
                windows::core::HSTRING::from(name),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            )
        };

        SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            attr,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );

        shfi.iIcon
    }
}

/// 列挙直後の仮アイコン（フォルダ/ファイル）。可視範囲ロール解決完了までの
/// プレースホルダとして `pane_controller` / `tree_controller` から使う。
/// 起動時に 1 回だけ `SHGetFileInfoW(SHGFI_USEFILEATTRIBUTES)` を呼んで保持する。
pub fn placeholder_icon_index(file_type: &FileType) -> i32 {
    use std::sync::OnceLock;
    static FOLDER: OnceLock<i32> = OnceLock::new();
    static FILE: OnceLock<i32> = OnceLock::new();
    if file_type.is_dir() {
        *FOLDER.get_or_init(|| get_file_icon_index_virtual(&FileType::Directory, ""))
    } else {
        *FILE.get_or_init(|| get_file_icon_index_virtual(&FileType::File, ""))
    }
}

pub fn get_file_icon_index(path: &Path) -> i32 {
    unsafe {
        let path_str = path.to_string_lossy().to_string();
        let path_hstring = windows::core::HSTRING::from(&path_str);

        if VirtualPath::is_shell_parsing_name(&path_str) {
            // シェルパーシング名（::{GUID}）はファイルシステム上に存在しないため、
            // SHParseDisplayName で PIDL を取得してから SHGFI_PIDL 経由でアイコンを取得する
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(path_hstring.as_ptr()), None, &mut pidl, 0, None).is_ok()
                && !pidl.is_null()
            {
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                SHGetFileInfoW(
                    PCWSTR(pidl as *const u16),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut shfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_PIDL | SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
                );
                windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
                return shfi.iIcon;
            }
            return 0;
        }

        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        SHGetFileInfoW(
            PCWSTR(path_hstring.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON,
        );

        shfi.iIcon
    }
}

/// 既定の [`RoleResolver`]。`SHGetFileInfoW` を用いてアイコン索引を解決する Win32
/// バックエンド。`RoleResolveJob` から呼び出され、UI スレッドへの通知は別経路
/// (`RoleResolvedNotifier`) を介して行う。将来 `RoleKind::Thumbnail` などを追加する際も
/// Win32/シェル API への接続として本モジュールで実装する（#534 サムネイル基盤と整合）。
pub struct DefaultRoleResolver;

impl RoleResolver for DefaultRoleResolver {
    fn resolve(&self, item: &RoleItem, kind: RoleKind) -> Result<RoleValue, AppError> {
        let idx = if item.is_virtual {
            get_file_icon_index_virtual(&item.file_type, &item.name)
        } else {
            get_file_icon_index(&item.path)
        };
        match kind {
            RoleKind::Icon => Ok(RoleValue::Icon(idx)),
            // 既定リゾルバはアイコン索引専用。サムネイル生成は Phase 2 の `ThumbnailResolver`
            // (`IShellItemImageFactory`) が担当し、投入は kind で resolver を選び分ける（#534）。
            // #534 のサムネイルゲートは既定 OFF のため通常ここへ Thumbnail は来ないが、万一
            // 到達した場合はアイコンへフォールバックする。
            RoleKind::Thumbnail => Ok(RoleValue::Icon(idx)),
        }
    }
}
