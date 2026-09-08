use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES};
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
            // クラウド 5 種は SVG リソース ID を統合スキームレジストリの単一ソースから引く
            // （旧・バリアント別ハードコード 107/108/109/111/112 を集約, #780）。新クラウド追加は
            // このパターンへ 1 行足すだけで済む（レジストリ側 svg_res_id と対で追加）。
            VirtualPath::SharePoint { .. }
            | VirtualPath::OneDrive { .. }
            | VirtualPath::GoogleDrive { .. }
            | VirtualPath::Dropbox { .. }
            | VirtualPath::Box { .. } => {
                match path
                    .service_type()
                    .and_then(crate::application::navigator::svg_res_id_for_service)
                {
                    Some(res_id) => load_svg_icon_or_stock(res_id, SIID_MYNETWORK),
                    None => load_stock_icon_copy(SIID_MYNETWORK),
                }
            }
            // SFTP / FTP / WebDAV / S3 はリモートサーバーを表すネットワークのストックアイコン。
            // S3 は接続型ファミリー（エンドポイント + 資格情報）なので、OAuth クラウド 5 種の
            // ようなサービスロゴは持たせず兄弟と揃える。
            VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::S3 { .. } => load_stock_icon_copy(SIID_MYNETWORK),
            // 検索結果タブは検索のストックアイコン（虫めがね）
            VirtualPath::Search { .. } => load_stock_icon_copy(SIID_FIND),
            // タグ集約タブは「タグ」セクション見出しと同じ値札 SVG（#1318）。見出しと同じ絵に
            // することで「いまタグの中に居る」がタブだけで読める。
            //
            // **タブだけはタグの色を出さない**（#1771 でツリーと一覧には出した）。この関数が
            // 受け取るのは `VirtualPath` 1 つで、色表（`TagState`）へ手が届かない——`tag://{id}`
            // から色を引くには、タブアイコンの取得口そのものに色表を配る必要がある。
            // タブは 1 枚で場所を表し、名前（`タグ: 作業中`）が既に「どのタグか」を出しているので、
            // 配線を増やしてまで色を足す理由は今のところ無い。
            VirtualPath::TagQuery { .. } => {
                load_svg_icon_or_stock(TAG_SECTION_SVG_RES_ID, SIID_FOLDER)
            }
        }
    }
}

fn load_svg_icon_or_stock(resource_id: u16, fallback: SHSTOCKICONID) -> HICON {
    crate::presentation::image_loader::ImageLoader::load_svg_as_hicon(resource_id, 16, 16, None)
        .unwrap_or_else(|_| unsafe { load_stock_icon_copy(fallback) })
}

/// セクション見出し（`pinned://` / `drives://` / `cloud://` / `wsl://`）のアイコン指定（#664）。
///
/// タブ（`HICON`）とツリー見出し（イメージリスト索引）で解決方法は異なるが、
/// 「どのリソースを使うか」の対応はここへ集約し、両呼び出し元が
/// [`section_header_icon`] から引く。
/// 「タグ」セクション見出しと `tag://{id}` タブが共有する値札 SVG のリソース ID（#1318）。
///
/// [`section_header_icon`] とタブアイコンの両方から引く。片方にリテラルを書くと、絵を
/// 差し替えた日に見出しとタブで別の絵が出る。
pub const TAG_SECTION_SVG_RES_ID: u16 = 116;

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
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;
    if path_str == HOME_ROOT_PATH {
        // 「ホーム」は UsersFiles シェルフォルダーのアイコンを流用する（#681）。ホームノードは
        // #656 以来この見た目で、疑似ルート化（`home://`）でアイコンを変えるとツリー上の
        // 同じ項目が別物に見えてしまう。
        Some(SectionHeaderIcon::ShellFolder(
            crate::presentation::utils::HOME_PARSING_NAME,
        ))
    } else if path_str == PINNED_ROOT_PATH {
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
    } else if path_str == crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH {
        // 「タグ」は値札 SVG（res 116, #1318）。集約ビューのタブと同じリソースを引く。
        Some(SectionHeaderIcon::Svg {
            res_id: TAG_SECTION_SVG_RES_ID,
            stock: SIID_FOLDER,
        })
    } else if path_str == WSL_ROOT_PATH {
        // 「WSL」はペンギン SVG（res 115, #658）。実 UNC パスのシェルアイコンを引くと
        // 9P マウントでディストリビューションが起動してしまうため、パスには触らない。
        Some(SectionHeaderIcon::Svg {
            res_id: 115,
            stock: SIID_FOLDER,
        })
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

// アイコン索引解決（`get_file_icon_index` / `get_file_icon_index_virtual` /
// `placeholder_icon_index`）は #694 で `infrastructure::system_icon` へ移設した。
// application 層（`item_model` / ロール解決）も参照するため、UI 部品を持たず OS 機能への
// 接続のみを担うこれらの関数は infrastructure が定義元となる。
