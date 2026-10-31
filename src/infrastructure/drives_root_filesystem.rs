//! A read-only pseudo file system that supplies the contents of the "Drives" section
//! (`drives://`).
//!
//! When the tree's "Drives" section heading is opened in the ListView, it lists the local drives
//! as items (#656). It replaces the old "PC" shell node: a synthetic view that has no real file
//! system of its own and bundles the local file system's `list_drives()`. It lists from the same
//! source as the tree's section-child construction (`build_tree_roots`).
//!
//! Read-only (`as_writable` / `as_compressible` are `None`).

use crate::domain::file_system::{FileItem, FileSystem, FileType};
use std::path::PathBuf;
use std::sync::Arc;

/// The pseudo path of `drives://` itself.
pub const DRIVES_ROOT_PATH: &str = "drives://";

/// Gets the Explorer display name (`SHGFI_DISPLAYNAME`) of a path.
/// A drive returns its name with the volume label (e.g. `ローカル ディスク (C:)`, #656), and a
/// special folder returns the localized name based on `desktop.ini` (`デスクトップ` etc., #657).
/// Returns None when it cannot be obtained (the caller falls back to the raw path string etc.).
///
/// Because it accesses the real path, a caller that can block on unready media or a disconnected
/// drive must wrap it in [`with_fail_critical_errors`].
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

/// Runs `f` with this thread's error mode temporarily set to `SEM_FAILCRITICALERRORS`.
/// This keeps shell API access to an unready removable / remote drive (a USB drive or CD with no
/// media, a disconnected mapped drive) from showing the "Please insert a disk" dialog or blocking
/// for a long time (an unready access returns an error immediately). The mode is restored
/// afterwards.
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

/// Builds the items directly under the "Drives" section (`drives://`) (#656 / #664).
///
/// Lists the local drives by their shell display names with the volume label. The names keep the
/// drive-letter order that `list_drives()` returns, and preventing the dialog / blocking on an
/// unready drive is delegated to [`with_fail_critical_errors`]. It is injected as a closure into
/// the unified pseudo file system
/// [`SectionRootFileSystem`](crate::infrastructure::section_root_filesystem).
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
        // MockFileSystem::list_drives returns ["C:\\"] by default.
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let items = build_drives_children(&local);
        assert_eq!(items.len(), 1);
        // The name is the shell display name (environment-dependent: `ローカル ディスク (C:)`
        // etc.). When it cannot be obtained it falls back to the raw drive string, so it is never
        // empty either way.
        assert!(!items[0].name.is_empty());
        assert!(items.iter().all(|i| i.file_type == FileType::Directory));
        assert_eq!(items[0].path, PathBuf::from("C:\\"));
    }

    /// With several drives, the drive-letter order returned by `list_drives()` must be kept as it
    /// is. The section does not sort by name (`preserves_listing_order`), so reordering or missing
    /// a drive here would make the DriveBar and the list disagree on order.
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

    /// The item metadata is fixed as a pseudo directory (size 0, no modification time, attributes
    /// 0). The display name is environment-dependent, but even if shell resolution fails it falls
    /// back to the raw drive string, so it is never empty.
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

    /// With no drives at all the list is empty (the section heading appears but has 0 items).
    #[test]
    fn test_no_drives_lists_nothing() {
        let local: Arc<dyn FileSystem> = local_with_drives(vec![]);
        assert!(build_drives_children(&local).is_empty());
    }

    /// Even if `list_drives()` fails, an empty list must be returned (`unwrap_or_default`). If this
    /// changed to a panic or error propagation, merely opening the section would bring navigation
    /// down.
    #[test]
    fn test_list_drives_error_lists_nothing() {
        let mock = local_with_drives(vec!["C:\\", "D:\\"]);
        mock.set_should_fail(true);
        let local: Arc<dyn FileSystem> = mock;
        assert!(build_drives_children(&local).is_empty());
    }
}
