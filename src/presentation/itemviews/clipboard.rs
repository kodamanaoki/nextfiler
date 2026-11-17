//! Windows clipboard integration for selected local files (#872).
//!
//! A shell-made `IDataObject` is created with
//! [`shell_binding::shell_data_object_of`](super::shell_binding::shell_data_object_of) (the
//! absolute PIDL route; unlike D&D #589, the parent folders need not be aligned) and placed on the
//! clipboard with `OleSetClipboard`. For a cut, `DROPEFFECT_MOVE` is stacked onto
//! `CFSTR_PREFERREDDROPEFFECT` to instruct the paste side (Explorer, etc.) to move (following
//! Explorer). It is limited to the local FS (guaranteed by the caller with
//! [`drag_source_local_paths`](crate::presentation::windows::window_state::file_operation_controller::FileOperationController::drag_source_local_paths)).
//!
//! The lifetime of the cut display (dimmed display) is held by [`ClipboardState`]. It keeps the
//! set of absolute paths of the cut items, and the [`CutDecorator`] attached to each list model
//! shows the rows contained in that set dimmed. When the clipboard content changes through another
//! app or our own copy, etc., it is checked with [`ClipboardState::is_superseded`] on
//! `WM_CLIPBOARDUPDATE`, and cleared if it has been replaced.
//!
//! At exit, [`flush_if_owned`] calls `OleFlushClipboard` **only when the data we placed is still
//! on the clipboard** (so that it can still be pasted after the app exits).
//!
//! The receiving side (paste, #873) is [`get_clipboard_transfer`]. It takes `CF_HDROP` out of the
//! data object obtained with `OleGetClipboard` using
//! [`shell_binding::hdrop_paths`](super::shell_binding::hdrop_paths), and decides copy / move from
//! `CFSTR_PREFERREDDROPEFFECT` (it becomes the same group of paths and the same material for the
//! decision as the external drop #588, so from there it can flow as it is into the existing route
//! of `evaluate_drop` → `submit_transfer`). Once a move has been performed,
//! `CFSTR_PERFORMEDDROPEFFECT` is written back with [`set_performed_drop_effect`] to tell the
//! cut source app that it is complete.
//!
//! Text copy of path strings (#863) is handled by [`set_clipboard_text`], and the assembly of the
//! string to place is in [`path_text`].
//!
//! Virtual files (cloud / archive, #874) have no real path and do not fit in `CF_HDROP`, so
//! sending out is handled by [`set_clipboard_virtual`] (the delayed-rendering own `IDataObject`;
//! the same implementation as D&D #597), and accepting by [`file_group`] (it materializes
//! `CFSTR_FILEDESCRIPTORW` into a temporary directory). Only when pasting virtual data we placed
//! ourselves into our own instance, delayed rendering is not gone through, and the record of
//! [`ClipboardState::own_virtual_source`] merges directly into the cross-FS transfer.

pub mod file_group;
pub mod history;
pub mod path_text;

use std::collections::HashSet;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_MOVE, OleFlushClipboard,
    OleGetClipboard, OleSetClipboard, ReleaseStgMedium,
};
use windows::core::{PCWSTR, w};

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::{FileItem, FileSystem};

use super::virtual_data_object::{
    collect::EntrySet, is_own_virtual_source, make_virtual_clipboard_data_object,
};

/// Places the selected local paths on the clipboard as a shell-made `IDataObject`. When `cut`,
/// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` is assigned. Returns the placed data object on
/// success, `None` on failure.
///
/// The returned object is the very one the clipboard now holds, so a paste of what we just placed
/// can use it (for the move's completion report) without reading the clipboard back (#3053).
///
/// # Safety preconditions
///
/// Call it from a UI thread on which COM/OLE is initialized (this app's main window has had
/// `OleInitialize` done). `shell_data_object_of` / `OleSetClipboard` require STA COM.
pub fn set_clipboard_paths(paths: &[PathBuf], cut: bool) -> Option<IDataObject> {
    if paths.is_empty() {
        return None;
    }
    // Use the absolute PIDL route, which does not need the parent folders to be aligned. The pins
    // of a `pinned://` listing can have different parents, so there are selections that cannot be
    // made with `shell_ui_object_of` (shared with the drag source), which assumes a single parent.
    let data = unsafe { super::shell_binding::shell_data_object_of(paths) }?;
    if cut && !set_preferred_drop_effect(&data, DROPEFFECT_MOVE) {
        // If the cut instruction cannot be stacked, placing on the clipboard itself is aborted,
        // to avoid the malfunction of what was meant as a move being pasted as a mere copy.
        return None;
    }
    // OleSetClipboard keeps a reference to the data object internally, so even if this `data` is
    // released after placing, the clipboard content stays alive (the cut display is tracked by
    // the sequence number).
    unsafe { OleSetClipboard(&data) }.ok()?;
    Some(data)
}

/// Places the selected non-local (cloud / archive) entries on the clipboard as a
/// delayed-rendering `IDataObject` (the same implementation as #597) (#874). `true` on success.
///
/// The real data is not placed; `open_read` runs when the paste side requests
/// `CFSTR_FILECONTENTS`. That is, **this data is valid only while the app is alive**, and how it
/// is handled at exit is decided by [`flush_if_owned`] (virtual data is not flushed).
///
/// `entries` may still be under collection (#1521). The recursive enumeration of a selection that
/// contains folders proceeds on a background thread, and **that thread** is waited for when the
/// paste side requests the descriptors. That is, the copy operation itself completes immediately,
/// and the UI thread does not wait for the enumeration.
///
/// Cut (move) is not handled. As in [`make_virtual_clipboard_data_object`], the effect is fixed to
/// copy, and the caller (`handle_clipboard_transfer`) rejects a non-local cut first.
///
/// # Safety preconditions
///
/// Call it from a UI thread on which COM/OLE is initialized (`OleSetClipboard` requires STA COM).
pub fn set_clipboard_virtual(fs: Arc<dyn FileSystem>, entries: Arc<EntrySet>) -> bool {
    if entries.is_empty() {
        return false;
    }
    let data = make_virtual_clipboard_data_object(fs, entries);
    unsafe { OleSetClipboard(&data) }.is_ok()
}

/// Calls `SetData` on `data` with `CFSTR_PREFERREDDROPEFFECT` (= `effect`). `true` on success.
fn set_preferred_drop_effect(data: &IDataObject, effect: DROPEFFECT) -> bool {
    set_effect_format(data, w!("Preferred DropEffect"), effect)
}

/// Calls `SetData` on `data` with `CFSTR_PERFORMEDDROPEFFECT` (= `effect`) (#873). `true` on
/// success.
///
/// A format for telling the cut source app **what the paste destination (= us) actually did**.
/// `DROPEFFECT_MOVE` means "the move, including the deletion of the original, was completed on the
/// paste side", and the source app does not delete on its own and only clears the cut display
/// (Explorer's dimmed display). NextFiler's move job does copy + delete itself, as with the
/// external drop (#588), so this is the correct declaration.
pub fn set_performed_drop_effect(data: &IDataObject, effect: DROPEFFECT) -> bool {
    set_effect_format(data, w!("Performed DropEffect"), effect)
}

/// Calls `SetData` on `data` with a clipboard format (registered by `name`) whose value is one
/// `DROPEFFECT`.
///
/// A 4-byte `HGLOBAL` (`DWORD` = `DROPEFFECT`) is made, and ownership is handed to the data
/// object with `fRelease = TRUE`. When `SetData` fails, ownership does not move, so the `HGLOBAL`
/// is freed.
fn set_effect_format(data: &IDataObject, name: PCWSTR, effect: DROPEFFECT) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(name) } as u16;
    if cf == 0 {
        return false;
    }
    let Some(hglobal) = alloc_dword(effect.0) else {
        return false;
    };
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hglobal },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // fRelease = TRUE: on success the data object is responsible for freeing hGlobal.
    let ok = unsafe { data.SetData(&fmt, &medium, true) }.is_ok();
    if !ok {
        // Ownership has not moved, so free it ourselves (to prevent a leak).
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }
    ok
}

/// Places text on the clipboard as `CF_UNICODETEXT` (#863). `true` on success.
///
/// Whereas [`set_clipboard_paths`] of #872 is the OLE route (`OleSetClipboard` + a shell-made
/// `IDataObject`), this uses the classic API (`OpenClipboard` → `EmptyClipboard` →
/// `SetClipboardData`). Text does not need delayed rendering and the real data (`HGLOBAL`) can
/// be placed as it is, so there is no reason to go through OLE, and the flush at app exit
/// ([`flush_if_owned`]) becomes unnecessary too.
///
/// The ownership record of [`ClipboardState`] (`own_seq`) is **not updated**. As a result the
/// clipboard's sequence number stays advanced, [`ClipboardState::is_superseded`] returns `true`
/// on `WM_CLIPBOARDUPDATE`, and the dimmed display of cut items is cleared (which is correct,
/// since the clipboard content was actually replaced).
///
/// # Safety preconditions
///
/// Call it from the UI thread. `owner` is the window that becomes the owner of the clipboard.
pub fn set_clipboard_text(owner: HWND, text: &str) -> bool {
    // The allocation is done **before opening the clipboard**. If the allocation failed after
    // `EmptyClipboard`, the user's previous clipboard content would just be erased and nothing
    // would be placed.
    let Some(hglobal) = alloc_utf16(text) else {
        return false;
    };

    // It fails while another app has the clipboard open, so retry for a short time only.
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }

    let ok = unsafe { EmptyClipboard() }.is_ok()
        // On success the clipboard becomes the owner of the HGLOBAL, so it is not freed.
        && match unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0))) } {
            Ok(_) => true,
            Err(e) => {
                log::warn!("SetClipboardData(CF_UNICODETEXT) failed: {:?}", e);
                false
            }
        };
    if !ok {
        // Ownership has not moved, so free it ourselves (to prevent a leak).
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Reads `CF_UNICODETEXT` from the clipboard (#1365). `None` if there is no text or it cannot be
/// opened.
///
/// # Safety preconditions
///
/// Call it from the UI thread. `owner` is the window that opens the clipboard.
pub fn get_clipboard_text(owner: HWND) -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
        return None;
    }
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        return None;
    }
    let text = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }
        .ok()
        .and_then(|handle| {
            let hglobal = HGLOBAL(handle.0);
            let ptr = unsafe { GlobalLock(hglobal) } as *const u16;
            if ptr.is_null() {
                return None;
            }
            // Read up to the trailing NUL. The allocation size (in bytes) is the upper limit, so
            // even data without a NUL does not read outside the allocation.
            let max = unsafe { GlobalSize(hglobal) } / 2;
            let units = unsafe { std::slice::from_raw_parts(ptr, max) };
            let len = units.iter().position(|&u| u == 0).unwrap_or(max);
            let text = String::from_utf16_lossy(&units[..len]);
            unsafe {
                let _ = GlobalUnlock(hglobal);
            }
            Some(text)
        });
    unsafe {
        let _ = CloseClipboard();
    }
    text
}

/// The clipboard format number of the registered image format `"PNG"` (#1367). Browsers and
/// Office place it alongside `CF_DIB`. It can hold the original including alpha, so it is read in
/// preference to `CF_DIB`.
fn png_clipboard_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// Whether the clipboard holds text or an image that can be pasted as a file (#1367). As with
/// [`clipboard_has_files`], it is determined with `IsClipboardFormatAvailable`, which does not
/// open the clipboard (because it is called every time from the menu's enablement check).
pub fn clipboard_has_pastable_content() -> bool {
    [
        CF_UNICODETEXT.0 as u32,
        CF_DIB.0 as u32,
        png_clipboard_format(),
    ]
    .into_iter()
    .any(|cf| cf != 0 && unsafe { IsClipboardFormatAvailable(cf) }.is_ok())
}

/// An image read from the clipboard (#1367). Interpreting the content (verifying the PNG,
/// converting `CF_DIB`) is done by [`crate::application::smart_paste`].
pub enum ClipboardImage {
    /// The bytes of the registered format `"PNG"` (unverified).
    Png(Vec<u8>),
    /// The bytes of `CF_DIB` (a packed DIB starting with `BITMAPINFOHEADER`, unverified).
    Dib(Vec<u8>),
}

/// Reads the image on the clipboard (#1367). Returns `"PNG"` if there is one, otherwise
/// `CF_DIB`. `None` if neither exists or it cannot be opened. `CF_DIB` is synthesized and
/// returned by the OS even when only `CF_BITMAP` / `CF_DIBV5` exist.
///
/// # Safety preconditions
///
/// Call it from the UI thread. `owner` is the window that opens the clipboard.
pub fn get_clipboard_image(owner: HWND) -> Option<ClipboardImage> {
    let png = png_clipboard_format();
    let has_png = png != 0 && unsafe { IsClipboardFormatAvailable(png) }.is_ok();
    let has_dib = unsafe { IsClipboardFormatAvailable(CF_DIB.0 as u32) }.is_ok();
    if !has_png && !has_dib {
        return None;
    }
    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        return None;
    }
    let image = has_png
        .then(|| read_open_clipboard_bytes(png))
        .flatten()
        .map(ClipboardImage::Png)
        .or_else(|| {
            has_dib
                .then(|| read_open_clipboard_bytes(CF_DIB.0 as u32))
                .flatten()
                .map(ClipboardImage::Dib)
        });
    unsafe {
        let _ = CloseClipboard();
    }
    image
}

/// Duplicates the whole `HGLOBAL` of `cf` from the open clipboard. It reads with the allocation
/// size (`GlobalSize`) as the upper limit, so even if the sender misstates the length of the
/// content, nothing outside the allocation is read.
fn read_open_clipboard_bytes(cf: u32) -> Option<Vec<u8>> {
    let handle = unsafe { GetClipboardData(cf) }.ok()?;
    let hglobal = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(hglobal) };
    let ptr = unsafe { GlobalLock(hglobal) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    unsafe {
        let _ = GlobalUnlock(hglobal);
    }
    (!bytes.is_empty()).then_some(bytes)
}

/// Places the image being previewed on the clipboard as `CF_DIB` (#1488).
///
/// `pixels` is top-down 32bpp PBGRA (exactly the form the preview holds), and `width` / `height`
/// are its actual size. Assembling the bytes to place is done by [`dib_bytes_from_pbgra`] as a
/// pure function, and this takes care only of the allocation and `SetClipboardData`.
///
/// # Safety preconditions
///
/// Call it from the UI thread. `owner` is the window that becomes the owner of the clipboard.
pub fn set_clipboard_image(owner: HWND, pixels: &[u32], width: i32, height: i32) -> bool {
    let Some(bytes) = dib_bytes_from_pbgra(pixels, width, height) else {
        return false;
    };
    // The allocation is done before opening the clipboard (for the same reason as
    // `set_clipboard_text`).
    let Some(hglobal) = alloc_bytes(&bytes) else {
        return false;
    };

    if !open_clipboard_with_retry(owner) {
        log::warn!("OpenClipboard failed; clipboard is busy");
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
        return false;
    }

    let ok = unsafe { EmptyClipboard() }.is_ok()
        // On success the clipboard becomes the owner of the HGLOBAL, so it is not freed.
        && match unsafe { SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hglobal.0))) } {
            Ok(_) => true,
            Err(e) => {
                log::warn!("SetClipboardData(CF_DIB) failed: {:?}", e);
                false
            }
        };
    if !ok {
        unsafe {
            let _ = GlobalFree(Some(hglobal));
        }
    }

    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Assembles top-down 32bpp PBGRA into the bytes of a `CF_DIB` (`BITMAPINFOHEADER` + pixels).
///
/// ## Why 24bpp, opaque, composited onto white
///
/// What the preview holds is **premultiplied alpha** (PBGRA). Placing it as it is in a 32bpp
/// `CF_DIB` would make most receivers (Paint, Word, Excel) read only the 3 bytes of BGR, on the
/// premise that `CF_DIB` has no alpha, so **the semi-transparent parts sink into black** (being
/// premultiplied, the more transparent, the closer the value is to 0). On the other hand, placing
/// only `CF_DIBV5`, which can hold alpha, would paste nothing in receivers that do not read V5.
///
/// So it is composited into **the look of being laid on white paper** and then placed as 24bpp.
/// The ground at the paste destination is often white, and in exchange for losing transparency
/// every receiver gets the same picture.
///
/// ## Bottom-up and 4-byte boundaries
///
/// `CF_DIB` is normally read with a positive `biHeight` (= bottom-up, the first row is the
/// bottom row of the image), and each row is padded to a 4-byte boundary. At 24bpp padding enters
/// unless the width is a multiple of 4, and forgetting it pastes an **obliquely distorted
/// picture**.
fn dib_bytes_from_pbgra(pixels: &[u32], width: i32, height: i32) -> Option<Vec<u8>> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    if w == 0 || h == 0 || pixels.len() < w.checked_mul(h)? {
        return None;
    }
    // The length of a 24bpp row (rounded up to a 4-byte boundary).
    let stride = w.checked_mul(3)?.checked_add(3)? & !3usize;
    let header = std::mem::size_of::<BITMAPINFOHEADER>();
    let image_size = stride.checked_mul(h)?;
    let mut out = vec![0u8; header.checked_add(image_size)?];

    let bih = BITMAPINFOHEADER {
        biSize: header as u32,
        biWidth: width,
        biHeight: height, // positive = bottom-up
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        biSizeImage: u32::try_from(image_size).ok()?,
        ..Default::default()
    };
    // SAFETY: `BITMAPINFOHEADER` is POD (only `repr(C)` integers), and the write destination is
    // the head of a buffer already allocated with the same size.
    out[..header].copy_from_slice(unsafe {
        std::slice::from_raw_parts(&bih as *const _ as *const u8, header)
    });

    for y in 0..h {
        // The first row of the output is the bottom row of the image (bottom-up).
        let src_row = h - 1 - y;
        let mut p = header + y * stride;
        for x in 0..w {
            let [b, g, r, a] = pixels[src_row * w + x].to_le_bytes();
            // Adding "the remainder of white" to the premultiplied value gives the look of being
            // laid on a white ground (`c + 255 * (1 - a)`. With a = 255 it stays c, with a = 0 it
            // is white).
            let rest = 255 - a as u32;
            out[p] = (b as u32 + rest).min(255) as u8;
            out[p + 1] = (g as u32 + rest).min(255) as u8;
            out[p + 2] = (r as u32 + rest).min(255) as u8;
            p += 3;
        }
    }
    Some(out)
}

/// Allocates a movable `HGLOBAL` holding `bytes` as they are. `None` on failure.
fn alloc_bytes(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, bytes.len()).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// Allocates a movable `HGLOBAL` holding `text` as UTF-16 + a terminating NUL. `None` on failure.
fn alloc_utf16(text: &str) -> Option<HGLOBAL> {
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    unsafe {
        let h = GlobalAlloc(GHND, std::mem::size_of_val(&utf16[..])).ok()?;
        let p = GlobalLock(h) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), p, utf16.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// Retries `OpenClipboard` for a short time only, because it fails while another process has it
/// open.
///
/// The total wait time is kept under 100ms (because it stops the UI thread). If it still cannot
/// be obtained, it gives up.
fn open_clipboard_with_retry(owner: HWND) -> bool {
    const ATTEMPTS: u32 = 5;
    const WAIT_MS: u32 = 20;
    for attempt in 0..ATTEMPTS {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return true;
        }
        if attempt + 1 < ATTEMPTS {
            unsafe { windows::Win32::System::Threading::Sleep(WAIT_MS) };
        }
    }
    false
}

/// Allocates a movable, zero-initialized `HGLOBAL` for one `DWORD` and writes `value`. `None` on
/// failure.
fn alloc_dword(value: u32) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, 4).ok()?;
        let p = GlobalLock(h) as *mut u32;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        *p = value;
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

/// One paste's worth taken out of the clipboard (#873).
pub struct ClipboardPaste {
    /// The local absolute paths of `CF_HDROP` (never empty).
    pub paths: Vec<PathBuf>,
    /// Whether it comes from a cut (`DROPEFFECT_MOVE` in `CFSTR_PREFERREDDROPEFFECT`).
    pub is_move: bool,
    /// The data object it was taken from. Used for writing back with
    /// [`set_performed_drop_effect`] after the move is performed.
    pub data: IDataObject,
}

/// Whether the clipboard holds files that can be pasted (#873, #874). It is called from the
/// menu's enablement check, so it is determined with `IsClipboardFormatAvailable`, which does not
/// open the clipboard.
///
/// In addition to `CF_HDROP` with real paths, virtual files (`CFSTR_FILEDESCRIPTORW`; an
/// attachment from another app and the cloud / archive items we placed ourselves are the same
/// format) can also be pasted (#874).
pub fn clipboard_has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok()
        || file_group::clipboard_has_file_group()
}

/// Takes one paste's worth out of the clipboard (#873). `None` if no files are placed.
///
/// # Safety preconditions
///
/// Call it from a UI thread on which COM/OLE is initialized (`OleGetClipboard` requires STA COM).
pub fn get_clipboard_transfer() -> Option<ClipboardPaste> {
    let data = unsafe { OleGetClipboard() }.ok()?;
    let paths = unsafe { super::shell_binding::hdrop_paths(&data) };
    if paths.is_empty() {
        return None;
    }
    // When the format is absent (= Explorer's "Copy", etc.), it is treated as a copy. Explorer
    // also defaults to copy.
    let is_move = read_drop_effect(&data, w!("Preferred DropEffect")).is_some_and(effect_is_move);
    Some(ClipboardPaste {
        paths,
        is_move,
        data,
    })
}

/// Reads the clipboard format registered under `name` (`DWORD` = `DROPEFFECT`) from `data`.
/// `None` if the format is absent, cannot be obtained, or the content is smaller than a `DWORD`.
///
/// The content is a block made by another app, so before reading it as a `DWORD`, **the medium
/// type and the size must be checked**. `GetData` can return a `tymed` other than the one
/// requested, and reading a block of fewer than 4 bytes as `*const u32` without a check would be
/// an out-of-bounds reference.
fn read_drop_effect(data: &IDataObject, name: PCWSTR) -> Option<u32> {
    let cf = unsafe { RegisterClipboardFormatW(name) } as u16;
    if cf == 0 {
        return None;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let mut medium = data.GetData(&fmt).ok()?;
        let value = if medium.tymed == TYMED_HGLOBAL.0 as u32
            && GlobalSize(medium.u.hGlobal) >= size_of::<u32>()
        {
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            if p.is_null() {
                None
            } else {
                let v = *p;
                let _ = GlobalUnlock(medium.u.hGlobal);
                Some(v)
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        value
    }
}

/// Whether the bit string of `DROPEFFECT` points at a move (#873).
///
/// The source app can set several bits (e.g. `COPY | MOVE`). Explorer treats it as a move if the
/// move bit is set, so this matches that.
fn effect_is_move(bits: u32) -> bool {
    bits & DROPEFFECT_MOVE.0 != 0
}

/// The clipboard-related state, one for the whole app (#872).
///
/// - `paths`: the set of local absolute paths being cut (shown dimmed). It is shared via `Arc`
///   with the [`CutDecorator`] attached to the models, and the renderer uses it for the dimmed
///   display. Empty = no dimmed display.
/// - `own_seq`: the clipboard sequence number **right after our own last `OleSetClipboard`**
///   (common to copy / cut). By comparing it with the current value, "is what we placed still on
///   the clipboard" is decided. It is used both for clearing the dimmed display
///   (`WM_CLIPBOARDUPDATE`) and for deciding whether to flush at exit.
///
/// The sequence number approach is taken because `OleIsCurrentClipboard` returns `Result<()>` in
/// windows-rs and collapses S_OK (current) and S_FALSE (not current), so the two cannot be told
/// apart. That the numbers match is equivalent to our data still being on the clipboard (the
/// number advances every time the clipboard changes).
#[derive(Default)]
pub struct ClipboardState {
    /// The set of local absolute paths being cut. Empty = no dimmed display of cut items.
    paths: Arc<Mutex<HashSet<PathBuf>>>,
    /// The sequence number right after our own last `OleSetClipboard`. `None` if nothing has been
    /// placed yet.
    own_seq: Option<u32>,
    /// The original source when the latest placement was virtual data (#874). `None` for a local
    /// placement. It is valid only while `own_seq` matches the current value, and it is
    /// referenced through [`own_virtual_source`](Self::own_virtual_source).
    virtual_source: Option<VirtualClipboardSource>,
    /// The history of what we placed ourselves (#1433). Only the merge point of placement
    /// (`FileOperationController::place_on_clipboard`) records it.
    history: history::ClipboardHistory,
}

/// The original source of virtual data (#874) that we placed on the clipboard ourselves.
///
/// Kept so that a paste inside our own instance merges into the existing cross-FS transfer job
/// instead of delayed rendering (materialization via `IStream`). It has the same intent as
/// merging an internal drop into `handle_internal_drop` on the D&D side, but whereas the D&D side
/// can restore the source from "the active pane's selection", the selection and the panes change
/// between the copy and the paste on the clipboard, so the values at the time of placement are
/// recorded.
#[derive(Clone)]
pub struct VirtualClipboardSource {
    /// The FS copied from.
    pub fs: Arc<dyn FileSystem>,
    /// The (path, display name) of the top-level items. On a flat-ID FS (Google Drive) the name
    /// cannot be restored from the path, so the display name at the time of selection is kept
    /// together (the same reason as #467).
    pub items: Vec<(PathBuf, String)>,
    /// The source key table of transfer following (#1319) fixed at copy time (`(source FS, item
    /// path) → identity key`, #2069 / #2073).
    ///
    /// The paths of `items` are in boundary form (`/remote/a.txt` for a connection FS, the
    /// trailing ID for a GD/Box node of the tree), so they cannot be restored from them. A paste
    /// can also happen after the selection or the panes have changed, so the keys are fixed **at
    /// the time of the copy** and mapped as they are (the same shape as
    /// `FrozenDragSource::transfer_tag_keys`).
    pub tag_keys: crate::application::tag_follow::TagSourceKeys,
}

impl ClipboardState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the shared handle attached to [`CutDecorator`] when a model is built
    /// (`build_list_model`).
    pub fn decorator(&self) -> CutDecorator {
        CutDecorator {
            paths: self.paths.clone(),
        }
    }

    /// The clipboard history (#1433).
    pub fn history(&self) -> &history::ClipboardHistory {
        &self.history
    }

    /// Writing to the clipboard history (#1433).
    pub fn history_mut(&mut self) -> &mut history::ClipboardHistory {
        &mut self.history
    }

    /// Whether there are items shown dimmed as cut.
    pub fn is_cut_active(&self) -> bool {
        !self.paths.lock().unwrap().is_empty()
    }

    /// Records our own copy placement (no dimmed display). Call it **right after**
    /// `OleSetClipboard` succeeds.
    pub fn mark_copy(&mut self) {
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = None;
    }

    /// Sets the cut set to `paths` and records the placement. Call it **right after**
    /// `OleSetClipboard` succeeds (so that the recorded number is the value after our placement).
    pub fn mark_cut(&mut self, paths: &[PathBuf]) {
        {
            let mut set = self.paths.lock().unwrap();
            set.clear();
            set.extend(paths.iter().cloned());
        }
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = None;
    }

    /// Records the copy placement of virtual data (cloud / archive, #874). Call it **right after**
    /// `OleSetClipboard` succeeds. There is no cut, so the dimmed display is not handled.
    pub fn mark_virtual_copy(
        &mut self,
        fs: Arc<dyn FileSystem>,
        items: Vec<(PathBuf, String)>,
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    ) {
        self.own_seq = Some(unsafe { GetClipboardSequenceNumber() });
        self.virtual_source = Some(VirtualClipboardSource {
            fs,
            items,
            tag_keys,
        });
    }

    /// Returns the original source only while the virtual data we placed is still on the
    /// clipboard (#874).
    ///
    /// `None` if it was replaced by another app's copy. The caller (paste) additionally checks the
    /// marker on the clipboard's real data side with [`clipboard_is_own_virtual`].
    pub fn own_virtual_source(&self) -> Option<&VirtualClipboardSource> {
        if !self.owns_clipboard() {
            return None;
        }
        self.virtual_source.as_ref()
    }

    /// Clears only the dimmed display of cut items (empties the set). `true` if the display state
    /// changed. `own_seq` (the record of clipboard ownership) is independent of the dimmed display,
    /// so it is not touched.
    pub fn clear_cut(&mut self) -> bool {
        let mut set = self.paths.lock().unwrap();
        let was_nonempty = !set.is_empty();
        set.clear();
        was_nonempty
    }

    /// Whether the clipboard has been replaced since our own placement. `false` if nothing has
    /// been placed yet.
    ///
    /// `WM_CLIPBOARDUPDATE` is also sent for our own `OleSetClipboard`, but then the recorded
    /// number matches the current value, so it is `false` (the dimmed display is not cleared).
    /// When another app's copy advances the number, it is `true`.
    pub fn is_superseded(&self) -> bool {
        match self.own_seq {
            Some(seq) => (unsafe { GetClipboardSequenceNumber() }) != seq,
            None => false,
        }
    }

    /// Whether the data we placed is still on the clipboard (deciding whether to flush at exit,
    /// #872).
    pub fn owns_clipboard(&self) -> bool {
        match self.own_seq {
            Some(seq) => (unsafe { GetClipboardSequenceNumber() }) == seq,
            None => false,
        }
    }
}

/// At exit, flushes the OLE clipboard **only when the data we placed is still on the clipboard**
/// (#872).
///
/// `OleSetClipboard` leaves only a reference to the data object, so if the process ends without a
/// flush, the content that was copied / cut can no longer be pasted in other apps. On the other
/// hand, `OleFlushClipboard` is not an API that "does nothing if not the owner"; it renders the
/// data object currently on the clipboard and releases the pointer. Calling it unconditionally
/// would, when the user copied in another app and then closed NextFiler, make us flush **even that
/// other app's delayed data**. So an ownership check must always be put in between.
///
/// When what we placed is virtual data (cloud / archive, #874), **do not flush**. A flush
/// materializes the bodies of all the placed descriptors, so depending on the selection it would
/// cause a full download from the cloud at exit (= the app does not finish, and traffic is
/// incurred). In this case the data on the clipboard becomes invalid when the app exits, and
/// later pastes fail (the behavior that follows from the nature of delayed rendering).
pub fn flush_if_owned(state: &ClipboardState) {
    if !state.owns_clipboard() {
        return;
    }
    if state.own_virtual_source().is_some() {
        log::debug!("skipping OleFlushClipboard: clipboard holds virtual (lazy) data");
        return;
    }
    if let Err(e) = unsafe { OleFlushClipboard() } {
        log::warn!("OleFlushClipboard failed on shutdown: {:?}", e);
    }
}

/// Whether the data on the clipboard is "virtual data placed by this very process" (#874).
///
/// Whereas [`ClipboardState::own_virtual_source`] is the app-side record, this looks at the
/// clipboard's real data. Only when both hold does it enter the efficient route of the internal
/// paste (cross-FS transfer from the recorded source).
///
/// # Safety preconditions
///
/// Call it from a UI thread on which COM/OLE is initialized (`OleGetClipboard` requires STA COM).
pub fn clipboard_is_own_virtual() -> bool {
    match unsafe { OleGetClipboard() } {
        Ok(data) => is_own_virtual_source(&data),
        Err(_) => false,
    }
}

/// A [`RowDecorator`] that refers to the set of paths being cut and shows the matching rows
/// dimmed (#872).
///
/// A lightweight decoration that only reads the set shared with [`ClipboardState`] via `Arc`, so
/// it is fine to be called from `data()` (per visible row, per redraw). When the set is empty,
/// there is always no decoration = it matches the current drawing.
#[derive(Clone)]
pub struct CutDecorator {
    paths: Arc<Mutex<HashSet<PathBuf>>>,
}

impl CutDecorator {
    /// Whether this row's path is being cut.
    fn is_cut(&self, path: &Path) -> bool {
        let set = self.paths.lock().unwrap();
        !set.is_empty() && set.contains(path)
    }
}

impl RowDecorator for CutDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        if self.is_cut(&item.path) {
            roles.dimmed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;

    fn file(path: &str) -> FileItem {
        FileItem::new(
            path.rsplit(['\\', '/']).next().unwrap_or(path).to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dimmed(dec: &CutDecorator, path: &str) -> bool {
        let mut roles = ItemRoles::default();
        dec.decorate(&file(path), &mut roles);
        roles.dimmed
    }

    #[test]
    fn default_state_is_inactive_and_never_dims() {
        let state = ClipboardState::new();
        assert!(!state.is_cut_active());
        // When the set is empty, no path is dimmed (= it matches the current drawing).
        assert!(!dimmed(&state.decorator(), "C:\\a.txt"));
    }

    #[test]
    fn mark_cut_dims_only_cut_paths() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[
            PathBuf::from("C:\\dir\\a.txt"),
            PathBuf::from("C:\\dir\\b.txt"),
        ]);
        assert!(state.is_cut_active());
        let dec = state.decorator();
        // Only the paths contained in the cut set are dimmed.
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
        // Paths not contained have no decoration.
        assert!(!dimmed(&dec, "C:\\dir\\c.txt"));
    }

    #[test]
    fn clear_removes_dim_and_deactivates() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        // A decoration handle attached to an existing model looks at the same set after clear and
        // stops the dimmed display (shared via Arc).
        let dec = state.decorator();
        assert!(dimmed(&dec, "C:\\dir\\a.txt"));

        let changed = state.clear_cut();
        assert!(changed, "clear while cut changes the display state");
        assert!(!state.is_cut_active());
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));

        // If there is already no decoration, clear changes nothing.
        assert!(!state.clear_cut());
    }

    #[test]
    fn re_marking_replaces_previous_cut_set() {
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        state.mark_cut(&[PathBuf::from("C:\\dir\\b.txt")]);
        let dec = state.decorator();
        // The old set is replaced.
        assert!(!dimmed(&dec, "C:\\dir\\a.txt"));
        assert!(dimmed(&dec, "C:\\dir\\b.txt"));
    }

    #[test]
    fn nothing_placed_means_not_owner_and_not_superseded() {
        // If nothing has ever been placed on the clipboard, neither the flush at exit nor the
        // clearing of the dimmed display runs. (An unconditional flush would drag in another
        // app's delayed data, so the default is "not the owner")
        let state = ClipboardState::new();
        assert!(!state.owns_clipboard());
        assert!(!state.is_superseded());
    }

    #[test]
    fn mark_copy_records_ownership_without_dimming() {
        // A copy is not dimmed, but ownership is recorded for the flush at exit.
        let mut state = ClipboardState::new();
        state.mark_copy();
        assert!(!state.is_cut_active());
        assert!(!dimmed(&state.decorator(), "C:\\dir\\a.txt"));
        // Right after recording, the clipboard has not moved, so it is still owned.
        assert!(state.owns_clipboard());
        assert!(!state.is_superseded());
    }

    #[test]
    fn preferred_effect_move_bit_decides_paste_mode() {
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE};

        // Cut (MOVE alone, in both Explorer and #872).
        assert!(effect_is_move(DROPEFFECT_MOVE.0));
        // The source app can set several candidates. If MOVE is included, it is treated as a move
        // (following Explorer).
        assert!(effect_is_move(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0));
        // Copy, link and no effect are not a move = a copy paste.
        assert!(!effect_is_move(DROPEFFECT_COPY.0));
        assert!(!effect_is_move(DROPEFFECT_LINK.0));
        assert!(!effect_is_move(DROPEFFECT_NONE.0));
    }

    fn mock_fs() -> Arc<dyn FileSystem> {
        Arc::new(crate::tests::mocks::MockFileSystem::new(vec![]))
    }

    #[test]
    fn virtual_copy_records_source_without_dimming() {
        // Virtual data (#874) is copy only. No dimmed display is applied, and only the source is
        // remembered for pasting.
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        assert!(!state.is_cut_active());
        assert!(!dimmed(&state.decorator(), "gdrive://1"));
        let source = state.own_virtual_source().expect("recorded");
        assert_eq!(source.items.len(), 1);
        assert_eq!(source.items[0].1, "a.txt");
    }

    /// Remembers the source key table of tags fixed at copy time (#1319 / #2069).
    ///
    /// The `items` of a connection file system are in boundary form (`/remote/a.txt`), so without
    /// this the paste side cannot look up the source's assignment (`sftp://host/remote/a.txt`). A
    /// paste can also happen after the selection or the panes have changed, so **going to look at
    /// the list or the tree at that point is too late** — the table fixed at copy time is mapped
    /// as it is.
    #[test]
    fn virtual_copy_remembers_the_tag_keys_confirmed_at_copy_time() {
        use std::collections::HashMap;

        let fs = mock_fs();
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            HashMap::from([(
                PathBuf::from("/remote/a.txt"),
                "sftp://host/remote/a.txt".to_string(),
            )]),
        );
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            fs,
            vec![(PathBuf::from("/remote/a.txt"), "a.txt".to_string())],
            tag_keys.clone(),
        );
        let source = state.own_virtual_source().expect("recorded");
        assert_eq!(source.tag_keys, tag_keys);
    }

    #[test]
    fn local_copy_or_cut_replaces_the_virtual_source() {
        // If the virtual source remained even after local items were placed again, the paste
        // would transfer old cloud items (disagreeing with the clipboard content).
        let mut state = ClipboardState::new();
        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        state.mark_copy();
        assert!(state.own_virtual_source().is_none());

        state.mark_virtual_copy(
            mock_fs(),
            vec![(PathBuf::from("gdrive://1"), "a.txt".to_string())],
            Default::default(),
        );
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        assert!(state.own_virtual_source().is_none());
    }

    #[test]
    fn clear_cut_keeps_ownership_record() {
        // Clearing the dimmed display and "whether we placed it" are separate axes. The ownership
        // record is kept even after the cut is cleared (the clearing also runs on
        // WM_CLIPBOARDUPDATE, and losing ownership there too would make the flush at exit stop
        // working at the notification right after our own cut).
        let mut state = ClipboardState::new();
        state.mark_cut(&[PathBuf::from("C:\\dir\\a.txt")]);
        assert!(state.owns_clipboard());
        state.clear_cut();
        assert!(!state.is_cut_active());
        assert!(state.owns_clipboard());
    }

    // ---- Assembling CF_DIB (#1488) ----

    /// Assembles one pixel of PBGRA (`u32` is little-endian in the order B, G, R, A).
    fn px(b: u8, g: u8, r: u8, a: u8) -> u32 {
        u32::from_le_bytes([b, g, r, a])
    }

    /// Skips the header and takes out the raw bytes of row `y` (in the order of the output).
    fn dib_row(bytes: &[u8], stride: usize, y: usize) -> &[u8] {
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        &bytes[header + y * stride..header + (y + 1) * stride]
    }

    /// **The output is bottom-up.** `CF_DIB` is read with its first row as the bottom row of the
    /// image when `biHeight` is positive, so placing it as top-down would paste it **upside
    /// down**.
    #[test]
    fn dib_rows_are_bottom_up() {
        // Width 4 (= no padding enters), height 2. The upper row is red and the lower row is blue.
        let red = px(0, 0, 255, 255);
        let blue = px(255, 0, 0, 255);
        let pixels = vec![red, red, red, red, blue, blue, blue, blue];
        let out = dib_bytes_from_pbgra(&pixels, 4, 2).expect("can be assembled");
        // The bottom row of the image (blue) comes first.
        assert_eq!(&dib_row(&out, 12, 0)[..3], &[255, 0, 0]);
        assert_eq!(&dib_row(&out, 12, 1)[..3], &[0, 0, 255]);
    }

    /// **Premultiplied alpha is composited onto white.** Placed as it is, the semi-transparent
    /// parts sink into black because the receiver reads only BGR (being premultiplied, the more
    /// transparent, the closer the value is to 0).
    #[test]
    fn premultiplied_pixels_are_composited_over_white() {
        // Fully transparent (all channels 0 since premultiplied) → becomes white.
        let clear = px(0, 0, 0, 0);
        // Semi-transparent red (premultiplied: R = 255 * 0.5 ≒ 128) → becomes pink mixed with
        // white.
        let half_red = px(0, 0, 128, 128);
        // Opaque black → stays black (it must not be lifted by the compositing).
        let black = px(0, 0, 0, 255);
        let out = dib_bytes_from_pbgra(&[clear, half_red, black, black], 4, 1).unwrap();
        let row = dib_row(&out, 12, 0);
        assert_eq!(&row[0..3], &[255, 255, 255], "transparent is white");
        assert_eq!(
            &row[3..6],
            &[127, 127, 255],
            "semi-transparent red is whitish red"
        );
        assert_eq!(&row[6..9], &[0, 0, 0], "opaque black stays black");
    }

    /// **Rows are padded to a 4-byte boundary.** At 24bpp padding enters unless the width is a
    /// multiple of 4, and forgetting it shifts every row and pastes an **obliquely distorted
    /// picture**.
    #[test]
    fn rows_are_padded_to_four_bytes() {
        // Width 3 → 3 * 3 = 9 bytes rounded up to 12.
        let white = px(255, 255, 255, 255);
        let out = dib_bytes_from_pbgra(&[white; 6], 3, 2).unwrap();
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        assert_eq!(out.len(), header + 12 * 2, "12 bytes per row x 2 rows");
        // The 3 bytes of padding are not touched (they stay zero).
        assert_eq!(&dib_row(&out, 12, 0)[9..12], &[0, 0, 0]);
    }

    /// The amount of pixels the header declares matches the number of bytes actually placed.
    #[test]
    fn the_header_declares_the_actual_payload_size() {
        let white = px(255, 255, 255, 255);
        let out = dib_bytes_from_pbgra(&[white; 6], 3, 2).unwrap();
        let header = std::mem::size_of::<BITMAPINFOHEADER>();
        // SAFETY: only reads back the head of a buffer into which the same type was just written.
        let bih: BITMAPINFOHEADER =
            unsafe { std::ptr::read_unaligned(out.as_ptr() as *const BITMAPINFOHEADER) };
        assert_eq!(bih.biSize, header as u32);
        assert_eq!(bih.biWidth, 3);
        assert_eq!(bih.biHeight, 2, "positive = bottom-up");
        assert_eq!(bih.biBitCount, 24);
        assert_eq!(bih.biPlanes, 1);
        assert_eq!(bih.biSizeImage as usize, out.len() - header);
    }

    /// An input whose dimensions and pixel count disagree returns nothing (nothing out of bounds
    /// is read).
    #[test]
    fn a_short_or_degenerate_source_yields_nothing() {
        let white = px(255, 255, 255, 255);
        assert!(
            dib_bytes_from_pbgra(&[white; 3], 4, 2).is_none(),
            "not enough pixels"
        );
        assert!(dib_bytes_from_pbgra(&[white], 0, 1).is_none());
        assert!(dib_bytes_from_pbgra(&[white], 1, 0).is_none());
        assert!(dib_bytes_from_pbgra(&[white], -1, 1).is_none());
    }
}
