use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Controls::{HIMAGELIST, ImageList_ReplaceIcon};
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_SMALLICON, SHGetFileInfoW,
    SHGetStockIconInfo, SHParseDisplayName, SHSTOCKICONID, SHSTOCKICONINFO, SIID_DESKTOPPC,
    SIID_MYNETWORK,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows::core::PCWSTR;

pub fn get_system_image_list(small: bool) -> HIMAGELIST {
    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let flags = SHGFI_SYSICONINDEX
            | if small {
                SHGFI_SMALLICON
            } else {
                SHGFI_LARGEICON
            };

        // SHGetFileInfo with empty path returns the system image list handle in the return value
        let result = SHGetFileInfoW(
            windows::core::w!(""),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );

        // The return value of SHGetFileInfo is the handle to the system image list
        HIMAGELIST(result as isize)
    }
}

/// タブ表示用アイコンを取得する。
///
/// 戻り値は呼び出し元が所有する `HICON`。
/// ImageList に追加した後は `DestroyIcon` で解放すること。
///
/// # 将来の拡張
/// `Physical` パスについては現在は汎用フォルダアイコンを返すが、
/// 将来は `path` が指す実際のフォルダアイコンを返す実装に切り替えられる。
pub fn get_tab_icon(path: &VirtualPath) -> HICON {
    unsafe {
        match path {
            VirtualPath::Physical(_) => {
                // SHGFI_USEFILEATTRIBUTES でファイルシステムアクセスなしに汎用フォルダアイコンを取得
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                let result = SHGetFileInfoW(
                    windows::core::w!("C:\\"),
                    FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_DIRECTORY.0),
                    Some(&mut shfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
                );
                if result != 0 && !shfi.hIcon.is_invalid() {
                    return shfi.hIcon;
                }
                load_stock_icon_copy(SIID_DESKTOPPC)
            }
            VirtualPath::Archive { archive_path, .. } => {
                let path_str = archive_path.to_string_lossy().to_string();
                let path_hstring = windows::core::HSTRING::from(&path_str);
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                let result = SHGetFileInfoW(
                    PCWSTR(path_hstring.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut shfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_SMALLICON,
                );
                if result != 0 && !shfi.hIcon.is_invalid() {
                    return shfi.hIcon;
                }
                load_stock_icon_copy(SIID_DESKTOPPC)
            }
            VirtualPath::Shell(shell_str) => {
                let hstring = windows::core::HSTRING::from(shell_str.as_str());
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                let result = SHGetFileInfoW(
                    PCWSTR(hstring.as_ptr()),
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    Some(&mut shfi),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_ICON | SHGFI_SMALLICON,
                );
                if result != 0 && !shfi.hIcon.is_invalid() {
                    return shfi.hIcon;
                }
                load_stock_icon_copy(SIID_DESKTOPPC)
            }
            VirtualPath::SharePoint { .. }
            | VirtualPath::OneDrive { .. }
            | VirtualPath::GoogleDrive { .. } => load_stock_icon_copy(SIID_MYNETWORK),
        }
    }
}

/// `SHGetStockIconInfo` でストックアイコンを取得して返す。
/// 戻り値は `DestroyIcon` で解放可能な所有済み `HICON`。
unsafe fn load_stock_icon_copy(siid: SHSTOCKICONID) -> HICON {
    unsafe {
        let mut info: SHSTOCKICONINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHSTOCKICONINFO>() as u32;
        SHGetStockIconInfo(siid, SHGSI_ICON | SHGSI_SMALLICON, &mut info)
            .ok()
            .and_then(|_| {
                if info.hIcon.is_invalid() {
                    None
                } else {
                    Some(info.hIcon)
                }
            })
            .unwrap_or(HICON(std::ptr::null_mut()))
    }
}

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

/// SharePoint SVG リソース (ID=107) をシステムイメージリストに追加してインデックスを返す。
/// 失敗した場合は -1 を返す（アイコンなし）。
pub fn add_sharepoint_icon_to_image_list() -> i32 {
    let h_icon =
        match crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(107, 16, 16) {
            Ok(icon) => icon,
            Err(_) => return -1,
        };
    unsafe {
        let image_list = get_system_image_list(true);
        // ImageList_AddIcon は C マクロ (= ImageList_ReplaceIcon(himl, -1, hicon))
        let index = ImageList_ReplaceIcon(image_list, -1, h_icon);
        let _ = DestroyIcon(h_icon);
        index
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
