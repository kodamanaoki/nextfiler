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

/// Where the tab icon of a physical path is taken from (#1376).
#[derive(Debug, PartialEq, Eq)]
enum TabIconSource {
    /// Query the real path with `SHGetFileInfoW` (local).
    RealPath,
    /// A drive root over the network (`L:\` etc.). The standard network drive icon.
    NetworkDriveRoot,
    /// Anything else over the network. A generic folder icon determined by the attributes alone.
    GenericFolder,
}

/// Do not query the real entity for a physical path over the network (#1376).
///
/// It is called from the UI thread every time a tab is added. `SHGetFileInfoW` on a real path
/// makes the shell go through `WNetGetResourceInformationW` to each network provider (including
/// WebDAV's WinHTTP), so on an unreachable server it does not return for about 21 seconds
/// (measured with a stopped stack). The restored tabs at startup and the tabs from argv were
/// exactly where the whole window froze. The network check (`is_network_path`) uses only the
/// string and the drive type and does not touch the real entity.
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

#[cfg(test)]
thread_local! {
    /// How many times [`get_tab_icon`] ran on this thread, so a test can tell that a route made
    /// no shell call (#3176).
    static TAB_ICON_FETCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The number of [`get_tab_icon`] calls on the current thread so far.
#[cfg(test)]
pub(crate) fn tab_icon_fetches_for_test() -> usize {
    TAB_ICON_FETCHES.with(std::cell::Cell::get)
}

/// Gets the icon for tab display.
///
/// The return value is an `HICON` owned by the caller.
/// Release it with `DestroyIcon` after adding it to the ImageList.
pub fn get_tab_icon(path: &VirtualPath) -> HICON {
    #[cfg(test)]
    TAB_ICON_FETCHES.with(|count| count.set(count.get() + 1));
    // A unit test's tab bar is a mock that drops the icon, and its thread has no COM apartment.
    // The shell calls below, run there in parallel, let COM unload `thumbcache.dll` under another
    // test's call and killed the test binary with 0xC0000005 (#3176), so a test build fetches
    // nothing. `cfg!` rather than `#[cfg]` keeps the shell path compiled and checked.
    if cfg!(test) {
        return HICON::default();
    }
    unsafe {
        match path {
            VirtualPath::Physical(p) => {
                let path_str = p.to_string_lossy();
                // Section pseudo roots (#656 / #657) cannot be resolved as real paths and would
                // fall to the folder icon, so use the same icon as the tree's section heading.
                // The resource is taken from the single source section_header_icon (shared with
                // the tree heading, #664).
                if let Some(icon) = section_header_icon(&path_str) {
                    return match icon {
                        SectionHeaderIcon::Svg { res_id, stock } => {
                            load_svg_icon_or_stock(res_id, stock)
                        }
                        SectionHeaderIcon::Stock(stock) => load_stock_icon_copy(stock),
                        // "Drives" reuses the icon of the PC shell folder (same as the tree).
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
                    // A drive root over the network gets the standard network drive icon.
                    TabIconSource::NetworkDriveRoot => return load_stock_icon_copy(SIID_DRIVENET),
                    // Anything else over the network does not query the real entity and falls to
                    // the generic folder below.
                    TabIconSource::GenericFolder => {}
                    TabIconSource::RealPath => {
                        // Get the proper icon from the real path.
                        // A drive root (C:\) gets the drive icon, an ordinary folder the folder
                        // icon.
                        let (result, shfi) = crate::infrastructure::system_icon::shell_file_info(
                            p,
                            FILE_FLAGS_AND_ATTRIBUTES(0),
                            SHGFI_ICON | SHGFI_SMALLICON,
                        );
                        if result != 0 && !shfi.hIcon.is_invalid() {
                            return shfi.hIcon;
                        }
                    }
                }
                // Fall back to the generic folder icon when the real path is not accessible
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
                // Take the icon from the outermost real archive file.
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
                // A shell virtual folder (::{GUID}) does not exist on the file system, so get its
                // PIDL with SHParseDisplayName and then get the proper icon via SHGFI_PIDL.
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
            // The 5 clouds take the SVG resource ID from the single source of the unified scheme
            // registry (consolidating the old per-variant hard-coded 107/108/109/111/112, #780).
            // Adding a new cloud only needs one more line in this pattern (added as a pair with
            // svg_res_id on the registry side).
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
            // SFTP / FTP / WebDAV / S3 get the network stock icon that stands for a remote server.
            // S3 belongs to the connection family (endpoint + credentials), so it is given no
            // service logo like the 5 OAuth clouds and is aligned with its siblings.
            VirtualPath::Sftp { .. }
            | VirtualPath::Ftp { .. }
            | VirtualPath::WebDav { .. }
            | VirtualPath::S3 { .. }
            | VirtualPath::Seafile { .. }
            | VirtualPath::Mega { .. } => load_stock_icon_copy(SIID_MYNETWORK),
            // A WPD device (phone, camera, #1401) gets the portable PC stock icon.
            VirtualPath::Wpd { .. } => load_stock_icon_copy(DEVICE_STOCK_ICON),
            // The search result tab gets the search stock icon (a magnifying glass)
            VirtualPath::Search { .. } => load_stock_icon_copy(SIID_FIND),
            // The tag aggregate tab gets the same price tag SVG as the "Tags" section heading
            // (#1318). With the same picture as the heading, "we are inside a tag now" can be read
            // from the tab alone.
            //
            // **Only the tab does not show the tag color** (#1771 added it to the tree and the
            // list). What this function receives is a single `VirtualPath`, and it cannot reach
            // the color table (`TagState`) — to look up a color from `tag://{id}`, the color table
            // would have to be distributed to the tab icon's entry point itself. A tab stands for
            // a location by itself, and its name (`タグ: 作業中`) already says "which tag", so
            // there is no reason for now to add the color at the cost of more wiring.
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

/// Icon specification of a section heading (`pinned://` / `drives://` / `cloud://` / `wsl://`)
/// (#664).
///
/// The tab (`HICON`) and the tree heading (image list index) resolve it differently, but the
/// mapping of "which resource to use" is gathered here, and both callers take it from
/// [`section_header_icon`].
/// Resource ID of the price tag SVG shared by the "Tags" section heading and the `tag://{id}` tab
/// (#1318).
///
/// Taken from both [`section_header_icon`] and the tab icon. If a literal were written in only one
/// of them, the heading and the tab would show different pictures on the day the picture is
/// swapped.
pub const TAG_SECTION_SVG_RES_ID: u16 = 116;

/// SVG resource ID of the "Synced folders" section heading (#1508).
pub const SYNCED_SECTION_SVG_RES_ID: u16 = 117;

pub enum SectionHeaderIcon {
    /// A custom SVG resource (`res_id`). Falls to the `stock` stock icon when it cannot be
    /// obtained.
    Svg { res_id: u16, stock: SHSTOCKICONID },
    /// The stock icon itself (a heading without a dedicated SVG. "Devices", #1401).
    Stock(SHSTOCKICONID),
    /// Reuses the system icon of the PC shell folder (parsing name) (the drives heading).
    ShellFolder(&'static str),
}

/// If the path string is a section heading, returns that heading's icon specification (`None` if
/// not applicable). The single source of icons, paired with the single source for display names
/// and root resolution (`section_spec`).
pub fn section_header_icon(path_str: &str) -> Option<SectionHeaderIcon> {
    use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
    use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
    use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
    use crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH;
    use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
    use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
    use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;
    if path_str == HOME_ROOT_PATH {
        // "Home" reuses the icon of the UsersFiles shell folder (#681). The Home node has looked
        // like this since #656, and changing the icon with the pseudo-root conversion (`home://`)
        // would make the same item look different in the tree.
        Some(SectionHeaderIcon::ShellFolder(
            crate::presentation::utils::HOME_PARSING_NAME,
        ))
    } else if path_str == PINNED_ROOT_PATH {
        // "Pinned" has a dedicated push pin SVG (res 114).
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
        // "Tags" has the price tag SVG (res 116, #1318). It takes the same resource as the
        // aggregate view's tab.
        Some(SectionHeaderIcon::Svg {
            res_id: TAG_SECTION_SVG_RES_ID,
            stock: SIID_FOLDER,
        })
    } else if path_str == SYNCED_ROOT_PATH {
        // "Synced folders" has an SVG of a cloud + sync arrows (res 117, #1508).
        Some(SectionHeaderIcon::Svg {
            res_id: SYNCED_SECTION_SVG_RES_ID,
            stock: SIID_FOLDER,
        })
    } else if path_str == WSL_ROOT_PATH {
        // "WSL" has a penguin SVG (res 115, #658). Fetching the shell icon of a real UNC path
        // would start the distribution through the 9P mount, so the path is not touched.
        Some(SectionHeaderIcon::Svg {
            res_id: 115,
            stock: SIID_FOLDER,
        })
    } else if path_str == DEVICES_ROOT_PATH {
        // "Devices" has the portable PC stock icon (#1401). It has no dedicated SVG.
        Some(SectionHeaderIcon::Stock(DEVICE_STOCK_ICON))
    } else {
        None
    }
}

/// The stock icon used for WPD devices (the `devices://` heading, each device, and `wpd://` tabs).
///
/// `SIID_MOBILEPC` is not used because on Windows 11 it returns an icon with no content (0 opaque
/// pixels; it became a black square in the tree and the tabs). `SIID_DEVICECELLPHONE`
/// (imageres.dll,-47) is drawn (measured in #1401).
pub const DEVICE_STOCK_ICON: SHSTOCKICONID = SIID_DEVICECELLPHONE;

/// Returns the **index of the stock icon in the system image list** (`None` if it cannot be
/// obtained).
///
/// The tree's node icons are held as indexes into the system image list, so an `HICON` need not
/// be piled onto a custom list (the list does not grow with every tree rebuild).
pub fn stock_icon_system_index(siid: SHSTOCKICONID) -> Option<i32> {
    unsafe {
        let mut info: SHSTOCKICONINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHSTOCKICONINFO>() as u32;
        SHGetStockIconInfo(siid, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut info).ok()?;
        (info.iSysImageIndex >= 0).then_some(info.iSysImageIndex)
    }
}

/// Gets and returns a stock icon with `SHGetStockIconInfo`.
/// The return value is an owned `HICON` that can be released with `DestroyIcon`.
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

// The icon index resolution (`get_file_icon_index` / `get_file_icon_index_virtual` /
// `placeholder_icon_index`) was moved to `infrastructure::system_icon` in #694.
// The application layer (`item_model` / role resolution) refers to them too, so these functions,
// which have no UI parts and only connect to OS features, are defined in infrastructure.

// ---------------------------------------------------------------------------
// App icon (#2193)
// ---------------------------------------------------------------------------

/// Resource ID of the app icon (`1 ICON "assets/icons/nextfiler.ico"` in `resources.rc`).
///
/// It is the smallest ID of `RT_GROUP_ICON`, so it is also the **exe's own default icon** that
/// Explorer, the Jump List and the startup registration look at. The main window, the dialogs and
/// the tray fetch the same resource at run time.
pub const APP_ICON_RESOURCE_ID: u16 = 1;

/// Fetches the app icon at `size_px` on a side. **Every entry point of the main window, the
/// dialogs and the tray fetches it from here** (this is the only place that writes the ID of
/// `resources.rc` and `LoadImageW`).
///
/// It is loaded with `LR_SHARED`, so the OS caches it per (resource, size), and the caller does
/// **not** call `DestroyIcon` (destroying a shared handle would break the next call). Asking for a
/// size that is not in the `.ico` scales it from a nearby entry, so the requested value is limited
/// to what `SM_CXSMICON` / `SM_CXICON` give for the target DPI (what [`crate::app_icon::SIZES`]
/// covers is 100 / 125 / 150% for the small icon and 100 / 150% for the large icon. The large
/// icon's 125%, i.e. 40px, is a reduction from 48).
///
/// It cannot be fetched only when the resource is missing (the `ICON` line disappeared from
/// `resources.rc`). It returns `None`, and the caller falls to the OS default application icon.
pub fn app_icon(size_px: i32) -> Option<HICON> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{IMAGE_ICON, LR_SHARED, LoadImageW};

    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        // `MAKEINTRESOURCE(id)`: a pointer whose high word is 0 is taken as an ID.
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

/// Re-attaches the icons of a top-level window's title bar (`ICON_SMALL`) and of the taskbar and
/// Alt+Tab (`ICON_BIG`) at the size that fits the `dpi` of the monitor the window is on.
///
/// The `hIcon` / `hIconSm` of the class registration are at the system DPI size, so a window
/// created on a monitor of another DPI or moved there by `WM_DPICHANGED` is scaled and blurred. It
/// is called from 2 places: right after creation and on `WM_DPICHANGED`. If the icon cannot be
/// fetched it does nothing (the class icon stays).
///
/// # Safety
/// `hwnd` must be a live top-level window, and this must be called from the UI thread.
pub unsafe fn apply_app_icon(hwnd: windows::Win32::Foundation::HWND, dpi: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
        let size = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        if let Some(icon) = app_icon(size) {
            // The return value is the previous icon. It is a shared handle, so do not destroy it.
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

    /// A tab over the network does not query the real entity (#1376. If unreachable, it stalls for
    /// about 21 seconds).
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
        // Local is from the real path as before.
        assert_eq!(tab_icon_source(r"C:\", false), TabIconSource::RealPath);
        assert_eq!(tab_icon_source(r"C:\home", false), TabIconSource::RealPath);
    }
}

#[cfg(test)]
mod app_icon_tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    /// `ICON 1` of `resources.rc` is also in the test binary (`compile_for_everything` of
    /// `build.rs`), and can be fetched at every size the shell asks for.
    ///
    /// Fails when: the `ICON` line of `resources.rc` disappears / the ID changes. `LR_SHARED`
    /// scales from a nearby entry, so a match of size is not a check that "that entry is in the
    /// `.ico`" — `tests/app_icon_test.rs` guards that with the `.ico` directory.
    #[test]
    fn the_app_icon_resource_is_loadable_at_every_shell_size() {
        for &size in crate::app_icon::SIZES.iter() {
            let icon = app_icon(size as i32)
                .unwrap_or_else(|| panic!("cannot load the app icon at {size}px"));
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
            // The caller deletes the bitmaps `GetIconInfo` creates (the icon itself is shared, so
            // it is not deleted).
            unsafe {
                let _ = DeleteObject(info.hbmColor.into());
                let _ = DeleteObject(info.hbmMask.into());
            }
            assert!(got > 0, "{size}px: GetObjectW(hbmColor) failed");
            assert_eq!(
                (bmp.bmWidth, bmp.bmHeight),
                (size as i32, size as i32),
                "the actual size of the icon requested at {size}px differs"
            );
        }
    }
}
