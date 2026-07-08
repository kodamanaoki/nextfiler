use crate::domain::file_system::FileType;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_SMALLICON, SHGetFileInfoW,
    SHGetStockIconInfo, SHParseDisplayName, SHSTOCKICONID, SHSTOCKICONINFO, SIID_DESKTOPPC,
    SIID_FIND, SIID_FOLDER, SIID_MYNETWORK,
};
use windows::Win32::UI::WindowsAndMessaging::HICON;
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
pub fn get_tab_icon(path: &VirtualPath) -> HICON {
    unsafe {
        match path {
            VirtualPath::Physical(p) => {
                let path_str = p.to_string_lossy();
                // セクション疑似ルート（#656 / #657）は実パス解決できずフォルダーアイコンに
                // 落ちるため、ツリーのセクション見出しと同じアイコンを使う。使用リソースは
                // section_header_icon の単一ソースから引く（ツリー見出しと共有, #664）。
                if let Some(icon) = section_header_icon(&path_str) {
                    return match icon {
                        SectionHeaderIcon::Svg { res_id, stock } => {
                            load_svg_icon_or_stock(res_id, stock)
                        }
                        // 「ドライブ」は PC シェルフォルダーのアイコンを流用（ツリーと同一）。
                        SectionHeaderIcon::ShellFolder(parsing_name) => {
                            get_tab_icon(&VirtualPath::Shell(parsing_name.to_string()))
                        }
                    };
                }
                let path_hstring = windows::core::HSTRING::from(path_str.as_ref());
                // 実パスから本来のアイコンを取得する。
                // ドライブルート (C:\) はドライブアイコン、通常フォルダーはフォルダーアイコンになる。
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
                // 実パスにアクセスできない場合は汎用フォルダーアイコンにフォールバック
                let mut shfi: SHFILEINFOW = std::mem::zeroed();
                let result = SHGetFileInfoW(
                    PCWSTR(path_hstring.as_ptr()),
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
                // アイコンは最外の実アーカイブファイルから取得する。
                let path_str = archive_path
                    .outermost_physical_path()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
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
                // シェル仮想フォルダー (::{GUID}) はファイルシステム上に存在しないため、
                // SHParseDisplayName で PIDL を取得してから SHGFI_PIDL 経由で正規アイコンを取得する。
                let hstring = windows::core::HSTRING::from(shell_str.as_str());
                let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
                if SHParseDisplayName(PCWSTR(hstring.as_ptr()), None, &mut pidl, 0, None).is_ok()
                    && !pidl.is_null()
                {
                    let mut shfi: SHFILEINFOW = std::mem::zeroed();
                    let result = SHGetFileInfoW(
                        PCWSTR(pidl as *const u16),
                        FILE_FLAGS_AND_ATTRIBUTES(0),
                        Some(&mut shfi),
                        std::mem::size_of::<SHFILEINFOW>() as u32,
                        SHGFI_PIDL | SHGFI_ICON | SHGFI_SMALLICON,
                    );
                    windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const _));
                    if result != 0 && !shfi.hIcon.is_invalid() {
                        return shfi.hIcon;
                    }
                }
                load_stock_icon_copy(SIID_DESKTOPPC)
            }
            VirtualPath::SharePoint { .. } => load_svg_icon_or_stock(107, SIID_MYNETWORK),
            VirtualPath::OneDrive { .. } => load_svg_icon_or_stock(108, SIID_MYNETWORK),
            VirtualPath::GoogleDrive { .. } => load_svg_icon_or_stock(109, SIID_MYNETWORK),
            VirtualPath::Dropbox { .. } => load_svg_icon_or_stock(111, SIID_MYNETWORK),
            // アイコンリソース 112 は Phase 4 で追加する。未登録の間は SIID_MYNETWORK へフォールバックする。
            VirtualPath::Box { .. } => load_svg_icon_or_stock(112, SIID_MYNETWORK),
            // 検索結果タブは検索のストックアイコン（虫めがね）
            VirtualPath::Search { .. } => load_stock_icon_copy(SIID_FIND),
        }
    }
}

fn load_svg_icon_or_stock(resource_id: u16, fallback: SHSTOCKICONID) -> HICON {
    crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(resource_id, 16, 16)
        .unwrap_or_else(|_| unsafe { load_stock_icon_copy(fallback) })
}

/// セクション見出し（`pinned://` / `drives://` / `cloud://`）のアイコン指定（#664）。
///
/// タブ（`HICON`）とツリー見出し（イメージリスト索引）で解決方法は異なるが、
/// 「どのリソースを使うか」の対応はここへ集約し、両呼び出し元が
/// [`section_header_icon`] から引く。
pub enum SectionHeaderIcon {
    /// カスタム SVG リソース（`res_id`）。取得不能時は `stock` ストックアイコンへ。
    Svg { res_id: u16, stock: SHSTOCKICONID },
    /// PC シェルフォルダー（parsing name）のシステムアイコンを流用する（ドライブ見出し）。
    ShellFolder(&'static str),
}

/// パス文字列がセクション見出しなら、その見出しアイコン指定を返す（該当なしは `None`）。
/// 表示名/ルート解決の単一ソース（`section_spec`）と対を成す、アイコンの単一ソース。
pub fn section_header_icon(path_str: &str) -> Option<SectionHeaderIcon> {
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    if path_str == PINNED_ROOT_PATH {
        // 「ピン留め」は専用の押しピン SVG（res 114）。
        Some(SectionHeaderIcon::Svg {
            res_id: 114,
            stock: SIID_FOLDER,
        })
    } else if path_str == CLOUD_ROOT_PATH {
        Some(SectionHeaderIcon::Svg {
            res_id: 113,
            stock: SIID_MYNETWORK,
        })
    } else if path_str == DRIVES_ROOT_PATH {
        Some(SectionHeaderIcon::ShellFolder(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        ))
    } else {
        None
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
