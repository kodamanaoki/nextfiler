use crate::domain::virtual_path::VirtualPath;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    Common::ITEMIDLIST, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_SMALLICON, SHGSI_SYSICONINDEX,
    SHGetFileInfoW, SHGetStockIconInfo, SHParseDisplayName, SHSTOCKICONID, SHSTOCKICONINFO,
    SIID_DESKTOPPC, SIID_DEVICECELLPHONE, SIID_DRIVENET, SIID_FIND, SIID_FOLDER, SIID_MYNETWORK,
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

/// 物理パスのタブアイコンをどこから取るか（#1376）。
#[derive(Debug, PartialEq, Eq)]
enum TabIconSource {
    /// 実パスへ `SHGetFileInfoW` で問い合わせる（ローカル）。
    RealPath,
    /// ネットワーク越しのドライブルート（`L:\` 等）。標準のネットワークドライブアイコン。
    NetworkDriveRoot,
    /// ネットワーク越しのそれ以外。属性だけから決まる汎用フォルダーアイコン。
    GenericFolder,
}

/// ネットワーク越しの物理パスでは実体に問い合わせない（#1376）。
///
/// タブを足すたびに UI スレッドから呼ばれる。実パスの `SHGetFileInfoW` はシェルが
/// `WNetGetResourceInformationW` を経て各ネットワークプロバイダー（WebDAV の WinHTTP を含む）へ
/// 問い合わせるので、到達不能なサーバーでは約 21 秒返らない（停止中のスタックで実測）。
/// 起動時の復元タブ・argv のタブはまさにここで窓ごと止まっていた。ネットワーク越しの判定
/// （`is_network_path`）は文字列とドライブ種別だけで実体に触らない。
fn tab_icon_source(path: &str, is_network: bool) -> TabIconSource {
    if !is_network {
        return TabIconSource::RealPath;
    }
    let b = path.as_bytes();
    let drive_root = matches!(b, [l, b':'] | [l, b':', b'\\' | b'/'] if l.is_ascii_alphabetic());
    if drive_root {
        TabIconSource::NetworkDriveRoot
    } else {
        TabIconSource::GenericFolder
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
                        SectionHeaderIcon::Stock(stock) => load_stock_icon_copy(stock),
                        // 「ドライブ」は PC シェルフォルダーのアイコンを流用（ツリーと同一）。
                        SectionHeaderIcon::ShellFolder(parsing_name) => {
                            get_tab_icon(&VirtualPath::Shell(parsing_name.to_string()))
                        }
                    };
                }
                let path_hstring = windows::core::HSTRING::from(path_str.as_ref());
                match tab_icon_source(
                    &path_str,
                    crate::infrastructure::network_path::is_network_path(p),
                ) {
                    // ネットワーク越しのドライブルートは標準のネットワークドライブアイコン。
                    TabIconSource::NetworkDriveRoot => return load_stock_icon_copy(SIID_DRIVENET),
                    // それ以外のネットワーク越しは実体に問わず、下の汎用フォルダーへ落とす。
                    TabIconSource::GenericFolder => {}
                    TabIconSource::RealPath => {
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
                    }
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
            | VirtualPath::Box { .. }
            | VirtualPath::PCloud { .. } => {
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
            | VirtualPath::S3 { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. } => load_stock_icon_copy(SIID_MYNETWORK),
            // WPD デバイス（スマホ・カメラ、#1401）は携帯 PC のストックアイコン。
            VirtualPath::Wpd { .. } => load_stock_icon_copy(DEVICE_STOCK_ICON),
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

/// 「同期フォルダー」セクション見出しの SVG リソース ID（#1508）。
pub const SYNCED_SECTION_SVG_RES_ID: u16 = 117;

pub enum SectionHeaderIcon {
    /// カスタム SVG リソース（`res_id`）。取得不能時は `stock` ストックアイコンへ。
    Svg { res_id: u16, stock: SHSTOCKICONID },
    /// ストックアイコンそのもの（専用 SVG を持たない見出し。「デバイス」, #1401）。
    Stock(SHSTOCKICONID),
    /// PC シェルフォルダー（parsing name）のシステムアイコンを流用する（ドライブ見出し）。
    ShellFolder(&'static str),
}

/// パス文字列がセクション見出しなら、その見出しアイコン指定を返す（該当なしは `None`）。
/// 表示名/ルート解決の単一ソース（`section_spec`）と対を成す、アイコンの単一ソース。
pub fn section_header_icon(path_str: &str) -> Option<SectionHeaderIcon> {
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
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
    } else if path_str == SYNCED_ROOT_PATH {
        // 「同期フォルダー」は雲＋同期矢印の SVG（res 117, #1508）。
        Some(SectionHeaderIcon::Svg {
            res_id: SYNCED_SECTION_SVG_RES_ID,
            stock: SIID_FOLDER,
        })
    } else if path_str == WSL_ROOT_PATH {
        // 「WSL」はペンギン SVG（res 115, #658）。実 UNC パスのシェルアイコンを引くと
        // 9P マウントでディストリビューションが起動してしまうため、パスには触らない。
        Some(SectionHeaderIcon::Svg {
            res_id: 115,
            stock: SIID_FOLDER,
        })
    } else if path_str == DEVICES_ROOT_PATH {
        // 「デバイス」は携帯 PC のストックアイコン（#1401）。専用 SVG は持たない。
        Some(SectionHeaderIcon::Stock(DEVICE_STOCK_ICON))
    } else {
        None
    }
}

/// WPD デバイス（`devices://` 見出し・各デバイス・`wpd://` のタブ）に使うストックアイコン。
///
/// `SIID_MOBILEPC` は Windows 11 で中身の無いアイコン（不透明な画素 0。ツリーとタブで黒い四角に
/// なった）を返すので使わない。`SIID_DEVICECELLPHONE`（imageres.dll,-47）は描画される（#1401 で実測）。
pub const DEVICE_STOCK_ICON: SHSTOCKICONID = SIID_DEVICECELLPHONE;

/// ストックアイコンの**システムイメージリスト上の索引**を返す（取得できなければ `None`）。
///
/// ツリーのノードアイコンはシステムイメージリストの索引で持つので、`HICON` を
/// カスタムリストへ積み増さずに済む（ツリー再構築のたびにリストが育たない）。
pub fn stock_icon_system_index(siid: SHSTOCKICONID) -> Option<i32> {
    unsafe {
        let mut info: SHSTOCKICONINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHSTOCKICONINFO>() as u32;
        SHGetStockIconInfo(siid, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut info).ok()?;
        (info.iSysImageIndex >= 0).then_some(info.iSysImageIndex)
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

// ---------------------------------------------------------------------------
// アプリアイコン（#2193）
// ---------------------------------------------------------------------------

/// アプリアイコンのリソース ID（`resources.rc` の `1 ICON "assets/icons/nextfiler.ico"`）。
///
/// `RT_GROUP_ICON` の最小 ID なので、Explorer・ジャンプリスト・スタートアップ登録が見る
/// **exe 自身の既定アイコン**でもある。主窓・ダイアログ・トレイが実行時に引くのも同じ資源。
pub const APP_ICON_RESOURCE_ID: u16 = 1;

/// アプリアイコンを一辺 `size_px` で引く。**主窓・ダイアログ・トレイの全入口はここから引く**
/// （`resources.rc` の ID と `LoadImageW` を書く場所はここだけ）。
///
/// `LR_SHARED` で読むので (リソース, サイズ) ごとに OS がキャッシュし、呼び出し側は
/// `DestroyIcon` **しない**（共有ハンドルを壊すと次の呼び出しが壊れる）。`.ico` に無い
/// サイズを頼むと近いエントリから拡縮されるので、頼む値は `SM_CXSMICON` / `SM_CXICON` を
/// 対象 DPI で引いたものに限る（[`crate::app_icon::SIZES`] に揃えてあるのは小アイコンの
/// 100 / 125 / 150% と大アイコンの 100 / 150%。大アイコンの 125%＝40px は 48 からの縮小）。
///
/// 引けないのはリソースが無い（`resources.rc` から `ICON` 行が消えた）ときだけ。`None` を
/// 返し、呼び出し側は OS 既定のアプリケーションアイコンへ倒す。
pub fn app_icon(size_px: i32) -> Option<HICON> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{IMAGE_ICON, LR_SHARED, LoadImageW};

    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        // `MAKEINTRESOURCE(id)`: 上位語 0 のポインタは ID とみなされる。
        let name = PCWSTR(APP_ICON_RESOURCE_ID as usize as *const u16);
        match LoadImageW(
            Some(instance.into()),
            name,
            IMAGE_ICON,
            size_px,
            size_px,
            LR_SHARED,
        ) {
            Ok(handle) => Some(HICON(handle.0)),
            Err(e) => {
                log::warn!(
                    "LoadImageW(app icon {APP_ICON_RESOURCE_ID}, {size_px}px) failed: {e:?}"
                );
                None
            }
        }
    }
}

/// トップレベル窓のタイトルバー（`ICON_SMALL`）とタスクバー・Alt+Tab（`ICON_BIG`）の
/// アイコンを、その窓がいるモニターの `dpi` に合う大きさで付け直す。
///
/// クラス登録の `hIcon` / `hIconSm` はシステム DPI の大きさなので、別 DPI のモニターに
/// 建った窓や `WM_DPICHANGED` で移った窓では拡縮されてぼける。生成直後と `WM_DPICHANGED` の
/// 2 か所から呼ぶ。引けなければ何もしない（クラスのアイコンのまま）。
///
/// # Safety
/// `hwnd` が生きているトップレベル窓で、UI スレッドから呼ぶこと。
pub unsafe fn apply_app_icon(hwnd: windows::Win32::Foundation::HWND, dpi: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
        let size = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        if let Some(icon) = app_icon(size) {
            // 戻り値は前のアイコン。共有ハンドルなので破棄しない。
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(which as usize)),
                    Some(LPARAM(icon.0 as isize)),
                )
            };
        }
    }
}

#[cfg(test)]
mod tab_icon_source_tests {
    use super::{TabIconSource, tab_icon_source};

    /// ネットワーク越しのタブでは実体へ問い合わせない（#1376。到達不能なら約 21 秒止まる）。
    #[test]
    fn network_tab_icon_never_queries_the_real_path() {
        assert_eq!(
            tab_icon_source(r"\\10.255.255.1\share", true),
            TabIconSource::GenericFolder
        );
        assert_eq!(
            tab_icon_source(r"L:\work", true),
            TabIconSource::GenericFolder
        );
        assert_eq!(
            tab_icon_source(r"L:\", true),
            TabIconSource::NetworkDriveRoot
        );
        assert_eq!(tab_icon_source("L:", true), TabIconSource::NetworkDriveRoot);
        // ローカルは従来どおり実パスから。
        assert_eq!(tab_icon_source(r"C:\", false), TabIconSource::RealPath);
        assert_eq!(tab_icon_source(r"C:\home", false), TabIconSource::RealPath);
    }
}

#[cfg(test)]
mod app_icon_tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    /// `resources.rc` の `ICON 1` がテストバイナリにも載っていて（`build.rs` の
    /// `compile_for_everything`）、シェルが要求する全サイズで引けること。
    ///
    /// 落ちる条件: `resources.rc` の `ICON` 行が消えた／ID が変わった。`LR_SHARED` は近い
    /// エントリから拡縮するので、サイズの一致は「そのエントリが `.ico` にある」の検査には
    /// ならない——そこは `tests/app_icon_test.rs` が `.ico` のディレクトリで守る。
    #[test]
    fn the_app_icon_resource_is_loadable_at_every_shell_size() {
        for &size in crate::app_icon::SIZES.iter() {
            let icon = app_icon(size as i32)
                .unwrap_or_else(|| panic!("{size}px のアプリアイコンを引けない"));
            let mut info = ICONINFO::default();
            unsafe { GetIconInfo(icon, &mut info) }.expect("GetIconInfo");
            let mut bmp = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    info.hbmColor.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some(&mut bmp as *mut BITMAP as *mut _),
                )
            };
            // `GetIconInfo` が作るビットマップは呼び出し側が消す（アイコン自体は共有なので消さない）。
            unsafe {
                let _ = DeleteObject(info.hbmColor.into());
                let _ = DeleteObject(info.hbmMask.into());
            }
            assert!(got > 0, "{size}px: GetObjectW(hbmColor) が失敗");
            assert_eq!(
                (bmp.bmWidth, bmp.bmHeight),
                (size as i32, size as i32),
                "{size}px で頼んだアイコンの実寸が違う"
            );
        }
    }
}
