use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Controls::HIMAGELIST;
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGetFileInfoW,
};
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

pub fn get_file_icon_index(path: &Path) -> i32 {
    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON;

        // Use full path canonicalization or correct string handling
        // HSTRING from Path will handle basics, but ensure it's absolute for best results if not already.
        let path_str = path.to_string_lossy().to_string();
        let path_hstring = windows::core::HSTRING::from(&path_str);
        let pcwstr = PCWSTR(path_hstring.as_ptr());

        SHGetFileInfoW(
            pcwstr,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        );

        shfi.iIcon
    }
}
