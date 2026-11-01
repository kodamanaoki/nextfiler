//! Shared helpers that obtain shell-made objects (`IDataObject` / `IContextMenu`, etc.) from the
//! selected local paths. Two routes are used depending on whether the parent folders of the
//! targets are the same.
//!
//! - [`shell_ui_object_of`] (**assumes the same folder**): the same procedure as Explorer — bind to
//!   the `IShellFolder` of the parent folder and pass the relative PIDLs of the children (single
//!   level) to `GetUIObjectOf`. The drag source and right-click target of a file manager are
//!   always the current directory of the active pane = a single parent folder, so the drag source
//!   (#589, [`super::drag_source`]) and the shell context menu (#797,
//!   [`super::shell_context_menu`]) share it.
//! - [`shell_data_object_of`] (**the parents need not be the same**): creates an
//!   `IShellItemArray` from absolute PIDLs and obtains the data object with
//!   `BindToHandler(BHID_DataObject)`. It is used by clipboard placement (#872,
//!   [`super::clipboard`]), where items of different parents may be multi-selected, as in a
//!   `pinned://` listing.
//!
//! [`hdrop_paths`] for the opposite direction (data object → paths) is also placed here. The
//! external drop (#588, [`super::external_drop_target`]) and pasting from the clipboard (#873,
//! [`super::clipboard`]) use the same extraction.

use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IBindCtx, IDataObject, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, DragQueryFileW, HDROP, ILCreateFromPathW, ILFree, IShellFolder,
    SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder,
};
use windows::core::{Interface, PCWSTR};

/// Extracts the local paths of `CF_HDROP` from an `IDataObject`. A non-file drag or a failure to
/// obtain yields empty.
///
/// Shared by the external drop (#588) and pasting from the clipboard (#873). The only difference is
/// that the entry point is an `IDataObject` (the argument of `IDropTarget::DragEnter` for the
/// former, the return of `OleGetClipboard` for the latter); the handling after that is the same.
///
/// # Safety
///
/// Call from a COM-initialized thread (the main UI thread of this app).
pub(crate) unsafe fn hdrop_paths(data: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return Vec::new();
        };
        let paths = paths_from_hdrop(HDROP(medium.u.hGlobal.0));
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// Extracts the paths from an `HDROP` (a `DROPFILES` header + a NUL-separated,
/// double-NUL-terminated path list).
///
/// The parsing part of [`hdrop_paths`], minus the responsibility of releasing (`GetData` /
/// `ReleaseStgMedium`). The length is queried per item with `DragQueryFileW` to allocate, so paths
/// longer than `MAX_PATH` are not truncated either.
///
/// # Safety
///
/// `hdrop` must point to a valid `DROPFILES` buffer (the return of `GetData`, or one built with
/// `GlobalAlloc`). This function does not free it.
pub(crate) unsafe fn paths_from_hdrop(hdrop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let written = DragQueryFileW(hdrop, i, Some(&mut buf));
            // Do not go through `String`. A name that Explorer hands over is not necessarily valid
            // UTF-16, and a path that collapsed to U+FFFD becomes one that does not exist (#1563).
            paths.push(PathBuf::from(std::ffi::OsString::from_wide(
                &buf[..written as usize],
            )));
        }
        paths
    }
}

/// Converts to a wide string (NUL-terminated).
pub(crate) fn to_wide(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// Creates a shell-made `IDataObject` from the selected local paths, **even if the parent folders
/// are not the same** (#872).
///
/// Creates an `IShellItemArray` with `SHCreateShellItemArrayFromIDLists` from the **absolute**
/// PIDL of each path, and obtains the data object with `BindToHandler(BHID_DataObject)`. Unlike
/// [`shell_ui_object_of`], which binds to a single parent, even when pins in different parents are
/// multi-selected, as in a `pinned://` listing, they can be gathered into one data object. When
/// all paths have the same parent the result is the same too (the shell's standard data object
/// with `CF_HDROP` / `Shell IDList Array`), so clipboard placement uses this one (the drag source
/// [`super::drag_source`] keeps [`shell_ui_object_of`] as before to keep the same procedure as
/// Explorer). `None` on failure.
///
/// Note that passing `pidlFolder = NULL` and absolute PIDLs to `SHCreateDataObject` does not work.
/// `apidl` presumes PIDLs **relative** to `pidlFolder`, so it is not an error but yields an empty
/// data object with no file formats at all (measured: `CF_HDROP` is not put on the clipboard).
///
/// # Safety
///
/// Call from a COM-initialized thread (the main UI thread of this app).
pub(crate) unsafe fn shell_data_object_of(paths: &[PathBuf]) -> Option<IDataObject> {
    if paths.is_empty() {
        return None;
    }
    unsafe {
        // Collect the absolute PIDLs. If even one cannot be created, free them all and give up.
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let wide = to_wide(p.as_os_str());
            let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                ok = false;
                break;
            }
            pidls.push(pidl);
        }

        let result = if ok {
            let apidl: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
            SHCreateShellItemArrayFromIDLists(&apidl)
                .ok()
                .and_then(|a| {
                    a.BindToHandler::<Option<&IBindCtx>, IDataObject>(None, &BHID_DataObject)
                        .ok()
                })
        } else {
            None
        };
        for pidl in pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

/// From the selected local paths (assumed to be in the same folder), obtains the shell UI object
/// `T` (`IDataObject` / `IContextMenu`, etc.) for the child PIDLs via the `IShellFolder` of their
/// parent folder. `None` on failure.
///
/// # Safety
///
/// Call from a COM-initialized thread (the main UI thread of this app). `SHGetDesktopFolder` /
/// `BindToObject` / `ParseDisplayName` / `GetUIObjectOf` require COM.
pub(crate) unsafe fn shell_ui_object_of<T: Interface>(paths: &[PathBuf]) -> Option<T> {
    let parent = paths.first()?.parent()?;
    // This procedure presumes "bind to a single parent folder and resolve the children by
    // basename", so it does not hold when the selection spans several parents (e.g. multi-selecting
    // pins of different parents in pinned://). An item of the same name in the first parent could
    // be resolved to an item outside the selection, so verify that all paths have the same parent
    // and return `None` if not.
    if !paths.iter().all(|p| p.parent() == Some(parent)) {
        return None;
    }
    let parent_wide = to_wide(parent.as_os_str());
    unsafe {
        let desktop = SHGetDesktopFolder().ok()?;
        let parent_pidl = ILCreateFromPathW(PCWSTR(parent_wide.as_ptr()));
        if parent_pidl.is_null() {
            return None;
        }
        let bound = desktop.BindToObject::<_, IShellFolder>(parent_pidl, None);
        ILFree(Some(parent_pidl));
        let psf = bound.ok()?;

        // Collect the relative PIDLs of the children (file name, single level).
        let mut child_pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        let mut ok = true;
        for p in paths {
            let Some(name) = p.file_name() else {
                ok = false;
                break;
            };
            let name_wide = to_wide(name);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            let r = psf.ParseDisplayName(
                HWND(std::ptr::null_mut()),
                None,
                PCWSTR(name_wide.as_ptr()),
                None,
                &mut pidl,
                std::ptr::null_mut(),
            );
            if r.is_err() || pidl.is_null() {
                ok = false;
                break;
            }
            child_pidls.push(pidl);
        }

        let result = if ok && !child_pidls.is_empty() {
            let apidl: Vec<*const ITEMIDLIST> =
                child_pidls.iter().map(|p| *p as *const _).collect();
            psf.GetUIObjectOf::<T>(HWND(std::ptr::null_mut()), &apidl, None)
                .ok()
        } else {
            None
        };
        for pidl in child_pidls {
            ILFree(Some(pidl as *const _));
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use windows::Win32::Foundation::{
        DV_E_FORMATETC, E_FAIL, E_NOTIMPL, GlobalFree, HGLOBAL, POINT,
    };
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::DROPFILES;
    use windows::core::{BOOL, HRESULT, Ref, Result as WinResult, implement};

    /// Builds the bytes of a `DROPFILES` header + path list (NUL-separated, terminated by an empty
    /// string at the end = double NUL). When `wide=false`, it makes an ANSI list with
    /// `fWide=FALSE` (`DragQueryFileW` switches its interpretation by looking at this flag of the
    /// header, so the ANSI sent by non-Explorer sources is handled by the same route).
    fn dropfiles_bytes(paths: &[&str], wide: bool) -> Vec<u8> {
        let header = DROPFILES {
            pFiles: std::mem::size_of::<DROPFILES>() as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: BOOL(0),
            fWide: BOOL(i32::from(wide)),
        };
        let mut buf = Vec::new();
        buf.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&header).cast::<u8>(),
                std::mem::size_of::<DROPFILES>(),
            )
        });
        if wide {
            let mut list: Vec<u16> = Vec::new();
            for p in paths {
                list.extend(p.encode_utf16());
                list.push(0);
            }
            list.push(0);
            for unit in list {
                buf.extend_from_slice(&unit.to_le_bytes());
            }
        } else {
            for p in paths {
                buf.extend_from_slice(p.as_bytes());
                buf.push(0);
            }
            buf.push(0);
        }
        buf
    }

    /// Puts the bytes on an `HGLOBAL`. Ownership is the caller's.
    unsafe fn alloc_hglobal(bytes: &[u8]) -> HGLOBAL {
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).expect("GlobalAlloc");
            let p = GlobalLock(h).cast::<u8>();
            assert!(!p.is_null(), "GlobalLock");
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            let _ = GlobalUnlock(h);
            h
        }
    }

    /// Holds an `HGLOBAL` carrying a `DROPFILES` buffer and frees it in `Drop`.
    struct HDropBuffer(HGLOBAL);

    impl HDropBuffer {
        fn new(paths: &[&str], wide: bool) -> Self {
            Self(unsafe { alloc_hglobal(&dropfiles_bytes(paths, wide)) })
        }

        fn hdrop(&self) -> HDROP {
            HDROP(self.0.0)
        }
    }

    impl Drop for HDropBuffer {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalFree(Some(self.0));
            }
        }
    }

    /// Builds and parses a wide-character `DROPFILES`, and extracts the result as strings.
    fn parse_wide(paths: &[&str]) -> Vec<String> {
        let buf = HDropBuffer::new(paths, true);
        unsafe { paths_from_hdrop(buf.hdrop()) }
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn single_path_is_extracted() {
        assert_eq!(parse_wide(&[r"C:\dir\file.txt"]), vec![r"C:\dir\file.txt"]);
    }

    #[test]
    fn multiple_paths_keep_order_and_spaces() {
        // A multi-selection drop from Explorer. The separator is NUL, so a path with spaces stays
        // one item.
        let input = [
            r"C:\dir\a.txt",
            r"C:\dir\b b\c.txt",
            r"\\server\share\d.txt",
        ];
        assert_eq!(parse_wide(&input), input.to_vec());
    }

    #[test]
    fn unicode_paths_survive_including_surrogate_pairs() {
        // Even when Japanese (BMP) and surrogate pairs (emoji, 2 units in UTF-16) are mixed, the
        // length query returns the number of UTF-16 units, so buffer allocation does not break.
        let input = [r"C:\フォルダー\日本語ファイル.txt", r"C:\dir\🐈🗂️.txt"];
        assert_eq!(parse_wide(&input), input.to_vec());
    }

    #[test]
    fn empty_list_yields_no_paths() {
        // Even for a non-file drag, `CF_HDROP` itself may be carried as empty.
        assert!(parse_wide(&[]).is_empty());
    }

    #[test]
    fn long_path_is_not_truncated() {
        // The length is queried per item to allocate, so it is not cut even beyond MAX_PATH(260).
        let long = format!(r"\\?\C:\{}\file.txt", "a".repeat(300));
        assert_eq!(parse_wide(&[&long]), vec![long.clone()]);
        assert!(long.len() > 260);
    }

    #[test]
    fn ansi_list_is_decoded() {
        // Even for a source with `fWide=FALSE` (ANSI), `DragQueryFileW` converts to wide and
        // returns.
        let buf = HDropBuffer::new(&[r"C:\dir\a.txt", r"C:\dir\b.txt"], false);
        let paths = unsafe { paths_from_hdrop(buf.hdrop()) };
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\dir\a.txt"),
                PathBuf::from(r"C:\dir\b.txt")
            ]
        );
    }

    /// A test data object that supplies `CF_HDROP`. If `paths` is `None`, it imitates a drag
    /// without `CF_HDROP` (text, etc.). `GetData` returns a new `HGLOBAL` on every call, as the
    /// contract requires, and hands ownership to the receiver (`ReleaseStgMedium`). The test of the
    /// completion handling of pasting (#1433) uses it too.
    #[implement(IDataObject)]
    pub(crate) struct HdropDataObject {
        pub(crate) paths: Option<Vec<String>>,
    }

    impl IDataObject_Impl for HdropDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
            let f = unsafe { &*pformatetcin };
            let Some(paths) = self.paths.as_ref() else {
                return Err(DV_E_FORMATETC.into());
            };
            if f.cfFormat != CF_HDROP.0 || f.tymed & TYMED_HGLOBAL.0 as u32 == 0 {
                return Err(DV_E_FORMATETC.into());
            }
            let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
            let bytes = dropfiles_bytes(&refs, true);
            let h = unsafe { alloc_hglobal(&bytes) };
            if h.is_invalid() {
                return Err(E_FAIL.into());
            }
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(&self, _f: *const FORMATETC, _m: *mut STGMEDIUM) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn QueryGetData(&self, _f: *const FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn GetCanonicalFormatEtc(&self, _i: *const FORMATETC, _o: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(
            &self,
            _f: *const FORMATETC,
            _m: *const STGMEDIUM,
            _release: BOOL,
        ) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumFormatEtc(&self, _dir: u32) -> WinResult<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }

        fn DAdvise(
            &self,
            _f: *const FORMATETC,
            _advf: u32,
            _sink: Ref<IAdviseSink>,
        ) -> WinResult<u32> {
            Err(E_NOTIMPL.into())
        }

        fn DUnadvise(&self, _conn: u32) -> WinResult<()> {
            Err(E_NOTIMPL.into())
        }

        fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
            Err(E_NOTIMPL.into())
        }
    }

    #[test]
    fn hdrop_paths_reads_cf_hdrop_from_data_object() {
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\dir\a.txt".into(), r"C:\dir\b.txt".into()]),
        }
        .into();
        assert_eq!(
            unsafe { hdrop_paths(&data) },
            vec![
                PathBuf::from(r"C:\dir\a.txt"),
                PathBuf::from(r"C:\dir\b.txt")
            ]
        );
    }

    #[test]
    fn hdrop_paths_is_empty_without_cf_hdrop() {
        // A text-only drag, etc. A `GetData` failure is treated as "no paths", and the caller's
        // drop decision (`external_drop_effect_at`) returns not-allowed.
        let data: IDataObject = HdropDataObject { paths: None }.into();
        assert!(unsafe { hdrop_paths(&data) }.is_empty());
    }

    #[test]
    fn hdrop_paths_can_be_read_repeatedly() {
        // The contract is that `GetData` hands over a new copy every time and it is freed with
        // `ReleaseStgMedium`. Even a reused data object (pulled twice, at `DragEnter` and `Drop`)
        // does not come up empty the second time.
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\dir\a.txt".into()]),
        }
        .into();
        let first = unsafe { hdrop_paths(&data) };
        let second = unsafe { hdrop_paths(&data) };
        assert_eq!(first, second);
        assert_eq!(first, vec![PathBuf::from(r"C:\dir\a.txt")]);
    }
}
