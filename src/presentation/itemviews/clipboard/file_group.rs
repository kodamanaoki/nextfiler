//! Accepting virtual files from other apps (`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS`)
//! (#874).
//!
//! Data that has no real path, such as an Outlook attachment or mail body, or a preview from a
//! compression tool, does not come through `CF_HDROP`; it is placed on the clipboard split into
//! descriptors (what is how many bytes) and bodies (pulled one by one with `lindex`). Here the
//! descriptors are read and the data is **materialized into a temporary directory**, and from
//! then on it flows into the same `evaluate_drop` → `submit_transfer` route as pasting local
//! files (#873). The reason for fitting this shape is that the existing cross-FS transfer can be
//! used as it is even when the destination is a cloud.
//!
//! The zone the sender offers (`CFSTR_ZONEIDENTIFIER`) is written to every materialized file as
//! its Mark of the Web, which the transfer then carries (#3263). NextFiler's own sender offers it,
//! and a paste into another NextFiler window comes through here (measured in #3263). A sender that
//! offers no zone but names the archive the files come from through the shell items, as an
//! Explorer zip folder does, marks them with that archive's zone (#3294).
//!
//! Materialization is done **synchronously on the UI thread**. An `IDataObject` belongs to the
//! apartment it was obtained in, and handing it to a worker thread needs marshaling
//! (`CoMarshalInterThreadInterfaceInStream`), whereas the real data on this route is mostly mail
//! attachments and small, so it was judged not worth the complexity. When pasting from an app
//! that places huge data, the UI stops during materialization.
//!
//! The reverse direction (handing NextFiler's cloud / archive items to other apps) is
//! [`super::set_clipboard_virtual`] and
//! [`virtual_data_object`](crate::presentation::itemviews::virtual_data_object).

use std::fs;
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CLIPBRD_E_BAD_DATA, DV_E_FORMATETC, S_OK};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::{IStorage, StgCreateDocfile};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, STGM_CREATE, STGM_READWRITE,
    STGM_SHARE_EXCLUSIVE, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{OleGetClipboard, ReleaseStgMedium};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_SHELLIDLIST, CFSTR_ZONEIDENTIFIER,
    FD_ATTRIBUTES, FILEDESCRIPTORW, GPFIDL_DEFAULT, SHGetPathFromIDListEx,
};
use windows::core::HSTRING;

/// The result of materializing the virtual files on the clipboard into a temporary directory
/// (#874).
pub struct MaterializedGroup {
    /// The temporary directory materialized into. The caller deletes it after the transfer job
    /// completes.
    pub temp_dir: PathBuf,
    /// Absolute paths of the top-level items that become the transfer sources (directly under
    /// `temp_dir`). Never empty.
    pub paths: Vec<PathBuf>,
}

/// One descriptor (only the information needed for materialization).
struct GroupEntry {
    /// The path relative to the group (separators normalized, safety verified).
    rel_path: PathBuf,
    is_dir: bool,
}

/// Whether the clipboard holds a group of virtual files (`CFSTR_FILEDESCRIPTORW`). It is called
/// from the menu's enablement check, so it is determined with `IsClipboardFormatAvailable`,
/// which does not open the clipboard.
pub fn clipboard_has_file_group() -> bool {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) };
    cf != 0 && unsafe { IsClipboardFormatAvailable(cf) }.is_ok()
}

/// Materializes the virtual files on the clipboard into a temporary directory (#874). Returns
/// `None` when none is placed, the descriptors cannot be read, or not a single one could be
/// materialized (a half-made temporary directory is deleted).
///
/// # Safety preconditions
///
/// Call it from a UI thread on which COM/OLE is initialized (`OleGetClipboard` requires STA COM).
///
/// The read is marked as our own paste: a copy from another NextFiler window is our own data
/// object, read on the UI thread that built it, which otherwise refuses the body to a reader there
/// (#3370).
pub fn materialize_clipboard_file_group() -> Option<MaterializedGroup> {
    let data = unsafe { OleGetClipboard() }.ok()?;
    materialize_pasted_group(&data)
}

/// [`materialize_file_group`] marked as our own paste (#3370), split out of
/// [`materialize_clipboard_file_group`] so that a test can hand it our own sender on the thread
/// that built it.
fn materialize_pasted_group(data: &IDataObject) -> Option<MaterializedGroup> {
    crate::presentation::itemviews::virtual_data_object::reading_as_own_paste(|| {
        materialize_file_group(data)
    })
}

/// Materializes the virtual files `data` offers into a temporary directory, and marks every file
/// with the zone the sender offers (`CFSTR_ZONEIDENTIFIER`, #3263). The body of
/// [`materialize_clipboard_file_group`], split out so that a test can hand it a sender directly.
///
/// The mark rides on the later transfer as the source file's own mark: a local copy carries the
/// stream with the file, and the streaming copy reads it (`LocalFileSystem::fetched_copy_zone`,
/// #3213).
fn materialize_file_group(data: &IDataObject) -> Option<MaterializedGroup> {
    let entries = read_descriptors(data)?;
    if entries.is_empty() {
        return None;
    }

    let temp_dir = create_temp_dir()?;
    let single = entries.len() == 1;
    // Separate into buckets (temporary subdirectories `temp_dir/<n>/`) per top-level item.
    // A `FILEGROUPDESCRIPTORW` can contain several entries of the same name (copying several
    // attachments of the same name in Outlook, etc.). Writing them all to `temp_dir/<name>` would
    // let a later entry silently overwrite an earlier one, and the deduplication in
    // `top_level_names` would end in "only one is transferred while treated as a success".
    // Splitting into buckets lets everything be transferred without loss (a same-name conflict at
    // the destination is handled by the existing cross-FS transfer with an overwrite prompt).
    let (bucket_of, top_names) = assign_buckets(&entries);

    let mut ok = true;
    for (index, entry) in entries.iter().enumerate() {
        let dest = temp_dir
            .join(bucket_of[index].to_string())
            .join(&entry.rel_path);
        if entry.is_dir {
            ok = fs::create_dir_all(&dest).is_ok();
        } else {
            ok = dest.parent().is_none_or(|p| fs::create_dir_all(p).is_ok())
                && write_contents(data, index, single, &dest);
        }
        if !ok {
            log::warn!(
                "clipboard file group: failed to materialize {}",
                entry.rel_path.display()
            );
            break;
        }
    }
    if !ok {
        // A partly pasted state "looks like a success but is missing content", so it is not
        // created.
        let _ = fs::remove_dir_all(&temp_dir);
        return None;
    }

    // The format carries one zone for the transfer, so it marks every file, not only the first as
    // the shell does (#3236): a missing mark loses the protection, while an extra one costs only a
    // prompt and an Unblock checkbox. Folders are not marked, as in extraction (#3213).
    //
    // A limit: NextFiler's own sender answers the zone of its **first entry** (#3259), so a group
    // of mixed origins pasted from another NextFiler window (a tag view) gets the first entry's
    // zone on every file, or no mark when the first is unmarked. The per-file marks of #3260 go
    // to Explorer only.
    if let Some(zone) = read_offered_zone(data) {
        for (index, entry) in entries.iter().enumerate() {
            if entry.is_dir {
                continue;
            }
            let dest = temp_dir
                .join(bucket_of[index].to_string())
                .join(&entry.rel_path);
            // Best effort, as in extraction and copy (#3213): a temporary folder that cannot
            // hold the stream would otherwise make every paste of virtual files fail.
            if let Err(e) = crate::infrastructure::zone_identifier::write(&dest, zone) {
                log::warn!(
                    "clipboard file group: could not write the Mark of the Web on {}: {e}",
                    entry.rel_path.display()
                );
            }
        }
    }

    let paths: Vec<PathBuf> = top_names
        .iter()
        .enumerate()
        .map(|(bucket, name)| temp_dir.join(bucket.to_string()).join(name))
        .collect();
    if paths.is_empty() {
        let _ = fs::remove_dir_all(&temp_dir);
        return None;
    }
    Some(MaterializedGroup { temp_dir, paths })
}

/// Reads `CFSTR_FILEDESCRIPTORW` (`FILEGROUPDESCRIPTORW`) into a list of descriptors.
///
/// The content is a block made by another app, so the declared count is not taken at face value
/// and is **checked against the actual size**. If even one entry fails the validation of the
/// relative name ([`sanitize_rel_path`]), the whole group is given up (`None`) instead of
/// extracting only some and silently dropping the rest.
fn read_descriptors(data: &IDataObject) -> Option<Vec<GroupEntry>> {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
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
        let entries = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                None
            } else {
                let parsed = parse_group_descriptor(p, size);
                let _ = GlobalUnlock(medium.u.hGlobal);
                parsed
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        entries
    }
}

/// What the sender answered for `CFSTR_ZONEIDENTIFIER`.
enum ZoneAnswer<'a> {
    /// The format is not offered (`QueryGetData` declines it).
    NotOffered,
    /// Offered, but `GetData` refuses it ([`answer_for_error`]): the sender says there is no zone
    /// (NextFiler's own sender answers an unmarked origin so, #3259).
    Refused,
    /// Offered, but it could not be fetched otherwise (another error, another medium).
    Failed,
    /// The first bytes of the `HGLOBAL`, at most the four of the `DWORD` `URLZONE_*` (fewer when the
    /// block is shorter).
    Block(&'a [u8]),
}

/// Turns the sender's answer into the zone to mark the pasted files with (#3263). `None` puts no
/// mark.
///
/// - Not offered, or refused: no mark, as the shell does for the same answer (measured in #3263).
/// - `0` (the local machine): no mark, as the shell does (measured in #3236).
/// - `1`..=`4`: that zone.
/// - Anything else the sender offered but that cannot be read (out of range, shorter than a
///   `DWORD`, a failed fetch): Internet. The sender meant to mark the files, and an origin that
///   cannot be told is not trusted (the same rule as [`ZoneId::Unknown`], #2896).
///
/// [`ZoneId::Unknown`]: crate::domain::zone_identifier::ZoneId::Unknown
fn zone_from_answer(answer: ZoneAnswer<'_>) -> Option<crate::domain::zone_identifier::ZoneId> {
    use crate::domain::zone_identifier::ZoneId;
    match answer {
        ZoneAnswer::NotOffered | ZoneAnswer::Refused => None,
        ZoneAnswer::Failed => Some(ZoneId::Internet),
        ZoneAnswer::Block(bytes) => {
            let Some(id) = bytes.first_chunk::<4>().map(|b| u32::from_le_bytes(*b)) else {
                return Some(ZoneId::Internet);
            };
            match ZoneId::from_id(id) {
                ZoneId::LocalMachine => None,
                ZoneId::Unknown => Some(ZoneId::Internet),
                zone => Some(zone),
            }
        }
    }
}

/// Classifies a failed `GetData` of the zone.
///
/// A refusal reaches a paster in another process **as `CLIPBRD_E_BAD_DATA`**, not as the
/// sender's `DV_E_FORMATETC`: the OLE clipboard renders the format through `WM_RENDERFORMAT`, and
/// a render that fails leaves no data (measured in #3263 with NextFiler's own sender over an
/// unmarked zip, between two windows and from another process). Both are the sender's "none".
fn answer_for_error(code: windows::core::HRESULT) -> ZoneAnswer<'static> {
    if code == DV_E_FORMATETC || code == CLIPBRD_E_BAD_DATA {
        ZoneAnswer::Refused
    } else {
        ZoneAnswer::Failed
    }
}

/// Asks `data` once for the zone it offers (`CFSTR_ZONEIDENTIFIER`, `lindex = -1`, as the shell
/// asks, #3236) and interprets it with [`zone_from_answer`]. When the format is not offered at
/// all, the zone of the archive behind the shell items decides ([`zone_behind_shell_ids`], #3294).
fn read_offered_zone(data: &IDataObject) -> Option<crate::domain::zone_identifier::ZoneId> {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_ZONEIDENTIFIER) } as u16;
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
        if data.QueryGetData(&fmt) != S_OK {
            // A sender that offers no zone at all may still name the archive the files come
            // from: an Explorer zip folder offers the shell items, whose zip carries the mark the
            // shell's own copy writes (#3294). A refusal below is the sender's "none" and is kept.
            return zone_from_answer(ZoneAnswer::NotOffered)
                .or_else(|| zone_behind_shell_ids(data));
        }
        let mut medium = match data.GetData(&fmt) {
            Ok(medium) => medium,
            Err(e) => return zone_from_answer(answer_for_error(e.code())),
        };
        let zone = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                zone_from_answer(ZoneAnswer::Failed)
            } else {
                // Only the `DWORD`: `GlobalSize` is the size of the allocation, whose spare bytes
                // past what the sender wrote may be uninitialized, and a slice over them would be
                // undefined behavior even if they were never read (PR#3295 review).
                let len = size.min(std::mem::size_of::<u32>());
                let zone = zone_from_answer(ZoneAnswer::Block(std::slice::from_raw_parts(p, len)));
                let _ = GlobalUnlock(medium.u.hGlobal);
                zone
            }
        } else {
            zone_from_answer(ZoneAnswer::Failed)
        };
        ReleaseStgMedium(&mut medium);
        zone
    }
}

/// The zone of the archive behind the shell items `data` offers (`CFSTR_SHELLIDLIST`), for a
/// sender that offers no zone of its own (#3294). `None` puts no mark.
///
/// An Explorer zip folder offers `FileGroupDescriptorW` + `FileContents` + `Shell IDList Array`
/// and no `ZoneIdentifier`, while the shell's own copy out of it writes the zip's zone (measured in
/// #3263 and #3294, Windows 11 26300). The parent of the items is the zip itself when they are at
/// its root, or a folder inside it, which has no file system path; so the parent is walked up to
/// its nearest ancestor that has one ([`zone_behind_parent`]).
fn zone_behind_shell_ids(data: &IDataObject) -> Option<crate::domain::zone_identifier::ZoneId> {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_SHELLIDLIST) } as u16;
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
        if data.QueryGetData(&fmt) != S_OK {
            return None;
        }
        // A sender that fails to hand the items over names no archive: no mark, as for any
        // sender that offers no zone (the zone was never offered, so there is nothing unreadable).
        let mut medium = data.GetData(&fmt).ok()?;
        let parent = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                None
            } else {
                let parent = parent_idlist(p, size);
                let _ = GlobalUnlock(medium.u.hGlobal);
                parent
            }
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        zone_behind_parent(&parent?)
    }
}

/// Copies the parent ID list (with its terminator) out of a `CIDA` (`cidl`, then `cidl + 1`
/// offsets, the first of which is the parent's) of `size` bytes at `p`. `None` when a count, an
/// offset or an item ID would run past `size`, or the list has no terminator inside it.
///
/// It reads only the bytes it walks, one bounded unaligned read at a time, never a slice over the
/// whole block: `GlobalSize` is the size of the allocation, whose spare bytes may be uninitialized
/// (the same care as in [`read_offered_zone`], PR#3295 review).
///
/// # Safety
///
/// `p` points to at least `size` readable bytes.
unsafe fn parent_idlist(p: *const u8, size: usize) -> Option<Vec<u8>> {
    let read_u32 = |at: usize| -> Option<u32> {
        (at.checked_add(4)? <= size)
            .then(|| unsafe { std::ptr::read_unaligned(p.add(at) as *const u32) })
    };
    let read_u16 = |at: usize| -> Option<u16> {
        (at.checked_add(2)? <= size)
            .then(|| unsafe { std::ptr::read_unaligned(p.add(at) as *const u16) })
    };
    let cidl = read_u32(0)? as usize;
    // The offsets array must fit: one for the parent and one per item.
    let offsets_end = cidl.checked_add(1)?.checked_mul(4)?.checked_add(4)?;
    if offsets_end > size {
        return None;
    }
    let start = read_u32(4)? as usize;
    let mut at = start;
    loop {
        let cb = read_u16(at)? as usize;
        if cb == 0 {
            break;
        }
        // An item ID holds at least its own `cb`; a shorter one would loop in place.
        if cb < 2 {
            return None;
        }
        at = at.checked_add(cb)?;
    }
    let end = at + 2;
    let mut bytes = vec![0u8; end - start];
    // SAFETY: `start..end` was checked to lie inside the `size` readable bytes.
    unsafe { std::ptr::copy_nonoverlapping(p.add(start), bytes.as_mut_ptr(), end - start) };
    Some(bytes)
}

/// The zone of the archive at or above the absolute ID list `pidl` (terminated, as
/// [`parent_idlist`] copies it), for [`zone_behind_shell_ids`].
///
/// The list is cut back one item ID at a time until the shell resolves it to a file system path.
/// That nearest path decides: a **file** is the archive the items come from, and its mark is read
/// as the origin of a fetched copy ([`read_as_origin`], so an unreadable mark is Internet, as in
/// extraction, #3213; the local machine `0` puts no mark, as for an offered zone). A **folder**
/// is not an archive, so no mark (a namespace such as a phone has no path down to the desktop,
/// which is a folder).
///
/// [`read_as_origin`]: crate::infrastructure::zone_identifier::read_as_origin
fn zone_behind_parent(pidl: &[u8]) -> Option<crate::domain::zone_identifier::ZoneId> {
    use crate::domain::zone_identifier::ZoneId;
    // The start of each item ID; cutting at one of them leaves that many leading IDs.
    let mut starts = Vec::new();
    let mut at = 0usize;
    while let Some(cb) = pidl
        .get(at..at.checked_add(2)?)
        .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
    {
        if cb < 2 {
            break;
        }
        starts.push(at);
        at = at.checked_add(cb)?;
    }
    let mut cut = pidl.get(..at)?.to_vec();
    let mut path_buf = vec![0u16; 32768];
    loop {
        cut.extend_from_slice(&[0, 0]);
        // SAFETY: `cut` is a terminated ID list built from item IDs whose sizes were checked
        // above, and `path_buf` is a writable buffer of the length passed.
        let resolved = unsafe {
            SHGetPathFromIDListEx(
                cut.as_ptr() as *const ITEMIDLIST,
                &mut path_buf,
                GPFIDL_DEFAULT,
            )
        }
        .as_bool();
        cut.truncate(cut.len() - 2);
        if resolved {
            let len = path_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(path_buf.len());
            let path = PathBuf::from(std::ffi::OsString::from_wide(&path_buf[..len]));
            if !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                return None;
            }
            return match crate::infrastructure::zone_identifier::read_as_origin(&path) {
                Some(ZoneId::LocalMachine) => None,
                zone => zone,
            };
        }
        let last = starts.pop()?;
        cut.truncate(last);
    }
}

/// Interprets `FILEGROUPDESCRIPTORW` (`cItems` + an array of `FILEDESCRIPTORW`, both
/// `packed(1)`). `size` is the actual byte count of the block, and if the declared count exceeds
/// it, the data is treated as broken and the result is `None`.
///
/// # Safety
///
/// `p` must be a valid pointer from which at least `size` bytes can be read.
unsafe fn parse_group_descriptor(p: *const u8, size: usize) -> Option<Vec<GroupEntry>> {
    let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
    if size < 4 {
        return None;
    }
    let count = unsafe { std::ptr::read_unaligned(p as *const u32) } as usize;
    if count == 0 || size < 4 + count.checked_mul(fd_size)? {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // It is a packed struct, so copy it whole with an unaligned read before referring to it.
        let fd: FILEDESCRIPTORW =
            unsafe { std::ptr::read_unaligned(p.add(4 + i * fd_size) as *const FILEDESCRIPTORW) };
        let name_chars = fd.cFileName;
        let end = name_chars.iter().position(|&c| c == 0).unwrap_or(260);
        let name = String::from_utf16_lossy(&name_chars[..end]);
        let rel_path = sanitize_rel_path(&name)?;
        // The attributes only mean something when `FD_ATTRIBUTES` is set. Reading them without
        // looking at the flag would misread the uninitialized value of a sender that does not fill
        // in the attributes as a directory specification, and create a file that has a body as an
        // empty folder.
        let has_attrs = fd.dwFlags & FD_ATTRIBUTES.0 as u32 != 0;
        out.push(GroupEntry {
            rel_path,
            is_dir: has_attrs && fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
        });
    }
    Some(out)
}

/// Validates a group-relative name and turns it into a `PathBuf`. `None` if it is unexpected.
///
/// `cFileName` is a string the sending app can write freely, so joining it to the temporary
/// directory as it is would **let it write outside the directory** with `..\..\` or `C:\`. Both
/// `\` and `/` are accepted as separators, and it is rejected if any component is empty, `.`,
/// `..`, or a drive specification (containing `:`).
fn sanitize_rel_path(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let mut components = 0usize;
    for part in name.split(['\\', '/']) {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            return None;
        }
        out.push(part);
        components += 1;
    }
    if components == 0 { None } else { Some(out) }
}

/// Assigns each entry to a bucket per top-level item. The return value is `(entry → bucket
/// number, top-level names in bucket order)`. The number of buckets is `top_names.len()`. Every
/// entry belongs to some bucket, and its top-level item is contained in the returned `paths`
/// (i.e. no descriptor is left out of the transfer).
///
/// A new bucket is started under one of the following conditions. It does not depend on the
/// descriptor order of `FILEGROUPDESCRIPTORW` (the parent → child convention) and decides by the
/// first component alone.
///
/// - A single component (`a.txt` / `dir`): it is a top-level item itself. It is always split even
///   when the same name continues.
/// - The first component differs from the top-level name of the previous bucket (`dir2\b` after
///   `dir1\a`): no top-level item is missed even in a group without parent directory descriptors.
/// - The same `rel_path` already appeared in the current bucket (`dir\a` again after `dir\a`):
///   two same-name folders without parent descriptors are split into separate buckets, which
///   prevents overwriting at materialization.
///
/// Even in an abnormal order that starts with a child, a bucket is started with the first
/// component of that child as the top-level name (it is not silently dropped).
fn assign_buckets(entries: &[GroupEntry]) -> (Vec<usize>, Vec<PathBuf>) {
    use std::collections::HashSet;

    let mut bucket_of = Vec::with_capacity(entries.len());
    let mut top_names: Vec<PathBuf> = Vec::new();
    // The rel_paths already materialized in the current bucket (for deciding to split into a new
    // bucket when exactly the same path reappears).
    let mut seen_in_bucket: HashSet<PathBuf> = HashSet::new();
    for entry in entries {
        // It has passed `sanitize_rel_path`, so the first component always exists.
        let first = PathBuf::from(
            entry
                .rel_path
                .components()
                .next()
                .expect("sanitized rel_path has at least one component")
                .as_os_str(),
        );
        let is_top = entry.rel_path.components().count() == 1;
        let start_new = top_names.is_empty()
            || is_top
            || top_names.last() != Some(&first)
            || seen_in_bucket.contains(&entry.rel_path);
        if start_new {
            top_names.push(first);
            seen_in_bucket.clear();
        }
        seen_in_bucket.insert(entry.rel_path.clone());
        bucket_of.push(top_names.len() - 1);
    }
    (bucket_of, top_names)
}

/// Writes `CFSTR_FILECONTENTS` with `lindex = index` to `dest`. `true` on success.
///
/// The sender chooses the medium, so all three kinds are requested: `IStream` (ordinary files),
/// `HGLOBAL` (small data), and `IStorage` (compound documents such as an Outlook mail body).
///
/// When `single` (the group has only one entry), a fetch again with `lindex = -1` is also tried.
/// `lindex` originally points at which one in the group, but a sender that places single data
/// (.NET's `DataObject`, or static data after `OleFlushClipboard`) refuses an indexed request
/// with `DV_E_FORMATETC` and hands the data over only with `-1`, which points at "the whole".
/// With several entries, the same content would be written to every entry, so there is no
/// fallback.
fn write_contents(data: &IDataObject, index: usize, single: bool, dest: &Path) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) } as u16;
    if cf == 0 {
        return false;
    }
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index as i32,
        tymed: (TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0) as u32,
    };
    unsafe {
        let fetched = data.GetData(&fmt).or_else(|e| {
            if single {
                data.GetData(&FORMATETC { lindex: -1, ..fmt })
            } else {
                Err(e)
            }
        });
        let Ok(mut medium) = fetched else {
            return false;
        };
        let tymed = medium.tymed;
        let ok = if tymed == TYMED_ISTREAM.0 as u32 {
            match medium.u.pstm.as_ref() {
                Some(stream) => write_stream(stream, dest),
                None => false,
            }
        } else if tymed == TYMED_HGLOBAL.0 as u32 {
            let size = GlobalSize(medium.u.hGlobal);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            if p.is_null() {
                false
            } else {
                let bytes = std::slice::from_raw_parts(p, size);
                let ok = fs::write(dest, bytes).is_ok();
                let _ = GlobalUnlock(medium.u.hGlobal);
                ok
            }
        } else if tymed == TYMED_ISTORAGE.0 as u32 {
            match medium.u.pstg.as_ref() {
                Some(storage) => write_storage(storage, dest),
                None => false,
            }
        } else {
            false
        };
        ReleaseStgMedium(&mut medium);
        ok
    }
}

/// Writes the whole remainder of the `IStream` to `dest`. `true` on success.
///
/// `Read` may return less than requested (`S_FALSE`). A return of 0 bytes is taken as the end.
fn write_stream(stream: &IStream, dest: &Path) -> bool {
    let Ok(mut file) = fs::File::create(dest) else {
        return false;
    };
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut read: u32 = 0;
        let hr = unsafe {
            stream.Read(
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                buf.len() as u32,
                Some(&mut read),
            )
        };
        if hr.is_err() {
            return false;
        }
        if read == 0 {
            break;
        }
        if file.write_all(&buf[..read as usize]).is_err() {
            return false;
        }
    }
    file.flush().is_ok()
}

/// Writes the `IStorage` (compound document) to `dest` as a compound file. `true` on success.
fn write_storage(storage: &IStorage, dest: &Path) -> bool {
    let path = HSTRING::from(dest.as_os_str());
    let mode = STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
    let Ok(dest_storage) = (unsafe { StgCreateDocfile(&path, mode, None) }) else {
        return false;
    };
    unsafe {
        if storage.CopyTo(None, None, &dest_storage).is_err() {
            return false;
        }
        dest_storage.Commit(0).is_ok()
    }
}

/// Creates the temporary directory to materialize into. To avoid colliding with other processes
/// or with consecutive pastes in the same process, the name mixes the process ID, the time, and
/// a monotonically increasing counter.
fn create_temp_dir() -> Option<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static SEQ: AtomicU32 = AtomicU32::new(0);

    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("nextfiler-paste-{pid}-{stamp}-{seq}"));
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::zone_identifier::ZoneId;
    use crate::presentation::itemviews::virtual_data_object::collect::EntrySet;
    use crate::presentation::itemviews::virtual_data_object::{
        VirtualEntry, make_virtual_clipboard_data_object,
    };
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use std::sync::Arc;

    fn virtual_entry(rel_name: &str, is_dir: bool) -> VirtualEntry {
        VirtualEntry {
            path: PathBuf::from(if is_dir { "" } else { "gdrive://body" }),
            rel_name: rel_name.to_string(),
            size: if is_dir { None } else { Some(4) },
            is_dir,
            export: None,
        }
    }

    /// Pastes the group NextFiler's own clipboard sender offers over `entries` (every file has the
    /// body `body`), whose file system answers `zone`, and returns each file's mark keyed by its
    /// path relative to its bucket, plus each folder's mark.
    ///
    /// It asks from another thread than the sender's, as another window or process does; on the
    /// owner thread the sender would answer Internet for a zone still being resolved after a
    /// second (#3259), which could hide a missing "none".
    fn paste_marks(
        zone: Option<ZoneId>,
        entries: Vec<VirtualEntry>,
    ) -> Vec<(PathBuf, Option<ZoneId>)> {
        let fs = MockFileSystem::new(vec!["gdrive://body"]).with_fetched_copy_zone(zone);
        fs.set_read_data(PathBuf::from("gdrive://body"), b"body".to_vec());
        let data = make_virtual_clipboard_data_object(Arc::new(fs), EntrySet::ready(entries));
        let agile = windows::core::AgileReference::new(&data).expect("agile");
        let group = std::thread::spawn(move || {
            let data = agile.resolve().expect("resolve");
            materialize_file_group(&data).map(|g| g.temp_dir)
        })
        .join()
        .expect("join")
        .expect("materialized");
        let mut marks = Vec::new();
        for bucket in fs::read_dir(&group).expect("buckets") {
            let bucket = bucket.expect("bucket").path();
            let mut stack = vec![bucket.clone()];
            while let Some(dir) = stack.pop() {
                for item in fs::read_dir(&dir).expect("dir") {
                    let path = item.expect("item").path();
                    let rel = path.strip_prefix(&bucket).expect("rel").to_path_buf();
                    if path.is_dir() {
                        stack.push(path.clone());
                    }
                    marks.push((rel, crate::infrastructure::zone_identifier::read(&path)));
                }
            }
        }
        let _ = fs::remove_dir_all(&group);
        marks.sort_by(|a, b| a.0.cmp(&b.0));
        marks
    }

    /// The zone the sender offers lands on the pasted file. Fails when the format is not read.
    #[test]
    fn pasted_file_gets_the_zone_the_sender_offers() {
        let marks = paste_marks(
            Some(ZoneId::Restricted),
            vec![virtual_entry("a.txt", false)],
        );
        assert_eq!(
            marks,
            vec![(PathBuf::from("a.txt"), Some(ZoneId::Restricted))]
        );
    }

    /// A paste into another NextFiler window reads our own sender on the thread that built it (the
    /// UI thread), where an unmarked reader gets no body (#3370). **Fails when** the paste is not
    /// marked as our own: the body is refused and nothing is materialized.
    #[test]
    fn our_own_sender_is_pasted_on_the_thread_that_built_it() {
        let fs = MockFileSystem::new(vec!["gdrive://body"]);
        fs.set_read_data(PathBuf::from("gdrive://body"), b"body".to_vec());
        let data = make_virtual_clipboard_data_object(
            Arc::new(fs),
            EntrySet::ready(vec![virtual_entry("a.txt", false)]),
        );
        let group = materialize_pasted_group(&data).expect("materialized");
        let pasted = group.paths.first().expect("one file").clone();
        let body = fs::read(&pasted);
        let _ = fs::remove_dir_all(&group.temp_dir);
        assert_eq!(body.expect("body"), b"body");
    }

    /// A sender that refuses the zone (an unmarked origin) leaves the file unmarked. Fails when a
    /// zone is made up for it.
    #[test]
    fn no_zone_from_the_sender_leaves_no_mark() {
        let marks = paste_marks(None, vec![virtual_entry("a.txt", false)]);
        assert_eq!(marks, vec![(PathBuf::from("a.txt"), None)]);
    }

    /// The one zone covers every file of the group, those inside a folder and those after it
    /// included, while folders stay unmarked. Fails when only the first entry is marked (the
    /// shell's behavior, #3236), or when a folder is marked.
    #[test]
    fn zone_covers_every_file_of_the_group_but_no_folder() {
        let marks = paste_marks(
            Some(ZoneId::Internet),
            vec![
                virtual_entry("dir", true),
                virtual_entry("dir/a.txt", false),
                virtual_entry("dir/sub", true),
                virtual_entry("dir/sub/b.txt", false),
                virtual_entry("c.txt", false),
            ],
        );
        assert_eq!(
            marks,
            vec![
                (PathBuf::from("c.txt"), Some(ZoneId::Internet)),
                (PathBuf::from("dir"), None),
                (PathBuf::from("dir").join("a.txt"), Some(ZoneId::Internet)),
                (PathBuf::from("dir").join("sub"), None),
                (
                    PathBuf::from("dir").join("sub").join("b.txt"),
                    Some(ZoneId::Internet)
                ),
            ]
        );
    }

    /// The refusal of NextFiler's sender over an unmarked origin arrives as `CLIPBRD_E_BAD_DATA`
    /// in another window or process (measured in #3263). Fails when that is read as an unreadable
    /// zone, which would mark the file Internet.
    #[test]
    fn a_refusal_through_the_ole_clipboard_is_still_a_refusal() {
        assert!(matches!(
            answer_for_error(CLIPBRD_E_BAD_DATA),
            ZoneAnswer::Refused
        ));
        assert!(matches!(
            answer_for_error(DV_E_FORMATETC),
            ZoneAnswer::Refused
        ));
        assert!(matches!(
            answer_for_error(windows::Win32::Foundation::E_FAIL),
            ZoneAnswer::Failed
        ));
    }

    /// The rules of [`zone_from_answer`]. Fails when an answer the shell leaves unmarked gets a
    /// mark, or when a value the sender offered but that cannot be read is dropped instead of
    /// being treated as Internet.
    #[test]
    fn zone_answer_rules() {
        let block = |id: u32| id.to_le_bytes();
        assert_eq!(zone_from_answer(ZoneAnswer::NotOffered), None);
        assert_eq!(zone_from_answer(ZoneAnswer::Refused), None);
        assert_eq!(zone_from_answer(ZoneAnswer::Block(&block(0))), None);
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(1))),
            Some(ZoneId::Intranet)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(2))),
            Some(ZoneId::Trusted)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(3))),
            Some(ZoneId::Internet)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(4))),
            Some(ZoneId::Restricted)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(5))),
            Some(ZoneId::Internet)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&block(u32::MAX))),
            Some(ZoneId::Internet)
        );
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&[4, 0, 0])),
            Some(ZoneId::Internet)
        );
        assert_eq!(zone_from_answer(ZoneAnswer::Failed), Some(ZoneId::Internet));
        // A longer block (not built by `read_offered_zone`, which takes four bytes at most) still
        // reads only its first four.
        assert_eq!(
            zone_from_answer(ZoneAnswer::Block(&[2, 0, 0, 0, 0xff, 0xff, 0xff, 0xff])),
            Some(ZoneId::Trusted)
        );
    }

    /// Writes `dir/m.zip` holding `a.txt` and `sub/b.txt`, marked with `zone` (`None`: unmarked).
    fn zip_fixture(dir: &Path, zone: Option<ZoneId>) -> PathBuf {
        let zip_path = dir.join("m.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&zip_path).expect("create zip"));
        let options = zip::write::FileOptions::<()>::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("a.txt", options).expect("a.txt");
        zip.write_all(b"a").expect("write a");
        zip.add_directory("sub/", options).expect("sub");
        zip.start_file("sub/b.txt", options).expect("b.txt");
        zip.write_all(b"b").expect("write b");
        zip.finish().expect("finish zip");
        if let Some(zone) = zone {
            crate::infrastructure::zone_identifier::write(&zip_path, zone).expect("mark zip");
        }
        zip_path
    }

    /// Pastes `item` (a path the shell parses, such as one inside a zip folder) the way Explorer
    /// offers it — the data object of its parent shell folder — and returns the mark of the
    /// pasted file. Runs on its own STA thread, as the shell objects need COM.
    fn shell_paste_mark(item: PathBuf) -> Option<ZoneId> {
        std::thread::spawn(move || {
            let _com = crate::infrastructure::com_scope::ComScope::new();
            let data: IDataObject = unsafe {
                crate::presentation::itemviews::shell_binding::shell_ui_object_of(
                    std::slice::from_ref(&item),
                )
            }
            .expect("the shell's data object");
            let group = materialize_file_group(&data).expect("materialized");
            let pasted = group.paths.first().expect("one file").clone();
            let mark = crate::infrastructure::zone_identifier::read(&pasted);
            let _ = fs::remove_dir_all(&group.temp_dir);
            mark
        })
        .join()
        .expect("join")
    }

    /// A file pasted from a marked zip folder gets the zip's zone, at its root and in a folder
    /// inside it (the parent has no path there, so the walk goes up to the zip). Fails when the
    /// shell items are not read, or when the walk stops at the first item ID that has no path.
    #[test]
    fn a_file_from_a_marked_zip_folder_gets_the_zip_zone() {
        let work = tempfile::TempDir::new().expect("temp");
        let zip = zip_fixture(work.path(), Some(ZoneId::Internet));
        assert_eq!(shell_paste_mark(zip.join("a.txt")), Some(ZoneId::Internet));
        assert_eq!(
            shell_paste_mark(zip.join("sub").join("b.txt")),
            Some(ZoneId::Internet)
        );
    }

    /// An unmarked zip, or one marked as the local machine (`0`), leaves the pasted file
    /// unmarked. Fails when a zone is made up for an origin that has none.
    #[test]
    fn a_file_from_an_unmarked_zip_folder_gets_no_mark() {
        let work = tempfile::TempDir::new().expect("temp");
        let zip = zip_fixture(work.path(), None);
        assert_eq!(shell_paste_mark(zip.join("sub").join("b.txt")), None);
        crate::infrastructure::zone_identifier::write(&zip, ZoneId::LocalMachine).expect("mark");
        assert_eq!(shell_paste_mark(zip.join("a.txt")), None);
    }

    /// The absolute ID list of `path`, terminated, as a `CIDA` carries its parent.
    fn idlist_of(path: &Path) -> Vec<u8> {
        use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, ILGetSize};
        let wide = HSTRING::from(path.as_os_str());
        unsafe {
            let pidl = ILCreateFromPathW(&wide);
            assert!(!pidl.is_null(), "parse {}", path.display());
            let bytes =
                std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize)
                    .to_vec();
            ILFree(Some(pidl));
            bytes
        }
    }

    /// The nearest path decides: a folder is not an archive, even a marked one, while a marked
    /// file is. Fails when a folder's mark is taken as an archive's.
    #[test]
    fn a_folder_behind_the_items_gives_no_mark() {
        let work = tempfile::TempDir::new().expect("temp");
        let marked = work.path().join("x.txt");
        fs::write(&marked, b"x").expect("write");
        crate::infrastructure::zone_identifier::write(&marked, ZoneId::Internet).expect("mark");
        // The folder carries a mark too (NTFS allows one), so only the folder rule keeps it out.
        let folder = work.path().join("d");
        fs::create_dir(&folder).expect("dir");
        crate::infrastructure::zone_identifier::write(&folder, ZoneId::Internet).expect("mark");
        assert_eq!(zone_behind_parent(&idlist_of(&folder)), None);
        assert_eq!(
            zone_behind_parent(&idlist_of(&marked)),
            Some(ZoneId::Internet)
        );
    }

    /// Builds a `CIDA` of `cidl` items whose parent is `parent`, followed by `tail` bytes.
    fn cida(cidl: u32, parent: &[u8]) -> Vec<u8> {
        let header = 4 + 4 * (cidl as usize + 1);
        let mut bytes = cidl.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(header as u32).to_le_bytes());
        for _ in 0..cidl {
            // Every item points at the terminator of the parent, an empty child.
            bytes.extend_from_slice(&((header + parent.len() - 2) as u32).to_le_bytes());
        }
        bytes.extend_from_slice(parent);
        bytes
    }

    /// The parent ID list comes out of a `CIDA` with its terminator, and nothing past the block
    /// is read. Fails when a count, an offset or an item ID that runs past the block is followed.
    #[test]
    fn parent_idlist_is_bounded_by_the_block() {
        // Two item IDs (`cb` 4 and 3) and the terminator.
        let parent = [4u8, 0, 0xaa, 0xbb, 3, 0, 0xcc, 0, 0];
        let block = cida(1, &parent);
        let read = |b: &[u8]| unsafe { parent_idlist(b.as_ptr(), b.len()) };
        assert_eq!(read(&block), Some(parent.to_vec()));
        // Cut anywhere before the terminator's end: no list.
        for len in 0..block.len() {
            assert_eq!(read(&block[..len]), None, "cut at {len}");
        }
        // A count whose offsets do not fit.
        let mut huge = block.clone();
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read(&huge), None);
        // A parent offset past the block.
        let mut far = block.clone();
        far[4..8].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(read(&far), None);
        // An item ID of size 1 would never advance.
        assert_eq!(read(&cida(1, &[1u8, 0, 0, 0])), None);
    }

    fn entry(rel: &str, is_dir: bool) -> GroupEntry {
        GroupEntry {
            rel_path: sanitize_rel_path(rel).expect("valid rel path"),
            is_dir,
        }
    }

    #[test]
    fn sanitize_accepts_nested_names_and_normalizes_separators() {
        assert_eq!(
            sanitize_rel_path("dir\\sub\\a.txt"),
            Some(PathBuf::from("dir").join("sub").join("a.txt"))
        );
        // A sender may also write with `/` separators.
        assert_eq!(
            sanitize_rel_path("dir/a.txt"),
            Some(PathBuf::from("dir").join("a.txt"))
        );
    }

    #[test]
    fn sanitize_rejects_escapes_out_of_the_temp_dir() {
        // Going up to the parent, absolute paths and drive specifications can write outside the
        // temporary directory.
        assert_eq!(sanitize_rel_path(".."), None);
        assert_eq!(sanitize_rel_path("..\\..\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("C:\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("\\evil.txt"), None);
        assert_eq!(sanitize_rel_path("dir\\.\\a.txt"), None);
        assert_eq!(sanitize_rel_path(""), None);
    }

    /// Builds the byte sequence of a `FILEGROUPDESCRIPTORW` (`cItems` + a descriptor array). A
    /// reproduction of the block a sending app places.
    fn group_bytes(items: &[(&str, bool)]) -> Vec<u8> {
        let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
        let mut buf = Vec::with_capacity(4 + items.len() * fd_size);
        buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for (name, is_dir) in items {
            let mut fd = FILEDESCRIPTORW {
                dwFlags: FD_ATTRIBUTES.0 as u32,
                dwFileAttributes: if *is_dir {
                    FILE_ATTRIBUTE_DIRECTORY.0
                } else {
                    0
                },
                ..Default::default()
            };
            let mut chars = [0u16; 260];
            for (i, c) in name.encode_utf16().take(259).enumerate() {
                chars[i] = c;
            }
            fd.cFileName = chars;
            let bytes =
                unsafe { std::slice::from_raw_parts(&fd as *const _ as *const u8, fd_size) };
            buf.extend_from_slice(bytes);
        }
        buf
    }

    #[test]
    fn parses_names_and_directory_flag_from_group_descriptor() {
        let buf = group_bytes(&[("dir", true), ("dir\\a.txt", false)]);
        let parsed = unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.expect("parsed");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].rel_path, PathBuf::from("dir"));
        assert!(parsed[0].is_dir);
        assert_eq!(parsed[1].rel_path, PathBuf::from("dir").join("a.txt"));
        assert!(!parsed[1].is_dir);
    }

    #[test]
    fn directory_attribute_is_ignored_without_the_attributes_flag() {
        // The `dwFileAttributes` of a sender that does not set `FD_ATTRIBUTES` can be an
        // uninitialized value. Misreading it as a directory specification would create a file that
        // has a body as an empty folder.
        let mut buf = group_bytes(&[("a.txt", true)]);
        let flags_at = 4; // dwFlags comes right after cItems
        buf[flags_at..flags_at + 4].copy_from_slice(&0u32.to_le_bytes());
        let parsed = unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.expect("parsed");
        assert!(!parsed[0].is_dir);
    }

    #[test]
    fn rejects_group_descriptor_shorter_than_declared_count() {
        // Trusting a block that merely declares a large count would read memory outside the
        // allocation as descriptors.
        let buf = group_bytes(&[("a.txt", false)]);
        let truncated = &buf[..buf.len() - 1];
        assert!(unsafe { parse_group_descriptor(truncated.as_ptr(), truncated.len()) }.is_none());
        // A header-only or empty group is not accepted either.
        assert!(unsafe { parse_group_descriptor(buf.as_ptr(), 2) }.is_none());
        let empty = group_bytes(&[]);
        assert!(unsafe { parse_group_descriptor(empty.as_ptr(), empty.len()) }.is_none());
    }

    #[test]
    fn rejects_whole_group_when_any_name_escapes_the_temp_dir() {
        // If even one name is dangerous, the whole is given up instead of extracting only the safe
        // rest and making it look like a success.
        let buf = group_bytes(&[("ok.txt", false), ("..\\evil.txt", false)]);
        assert!(unsafe { parse_group_descriptor(buf.as_ptr(), buf.len()) }.is_none());
    }

    #[test]
    fn buckets_group_a_folder_with_its_descendants() {
        // A folder and its descendants gather in one bucket, and the next top-level item starts a
        // new bucket.
        let entries = vec![
            entry("dir", true),
            entry("dir\\a.txt", false),
            entry("dir\\sub\\b.txt", false),
            entry("c.txt", false),
        ];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 0, 0, 1]);
        assert_eq!(
            top_names,
            vec![PathBuf::from("dir"), PathBuf::from("c.txt")]
        );
    }

    #[test]
    fn same_named_top_levels_land_in_separate_buckets() {
        // This is the crux of this Issue: same-name top-level items are not overwritten onto the
        // same path but separated into different buckets.
        // Two files of the same name.
        let (bucket_of, top_names) =
            assign_buckets(&[entry("a.txt", false), entry("a.txt", false)]);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(top_names.len(), 2);
        assert_eq!(top_names[0], PathBuf::from("a.txt"));
        assert_eq!(top_names[1], PathBuf::from("a.txt"));

        // Two folders of the same name (each with a child). A child goes into the nearest
        // top-level bucket.
        let entries = vec![
            entry("dir", true),
            entry("dir\\a.txt", false),
            entry("dir", true),
            entry("dir\\a.txt", false),
        ];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 0, 1, 1]);
        assert_eq!(top_names.len(), 2);
    }

    #[test]
    fn bucket_starts_even_if_a_child_comes_first() {
        // Even in an abnormal order (starting with a child), a bucket is started (not silently
        // dropped).
        let (bucket_of, top_names) = assign_buckets(&[entry("dir\\a.txt", false)]);
        assert_eq!(bucket_of, vec![0]);
        assert_eq!(top_names, vec![PathBuf::from("dir")]);
    }

    #[test]
    fn distinct_top_levels_without_parent_descriptors_are_all_returned() {
        // Even in a group without parent directory descriptors (only children whose first
        // components differ), no top-level item is missed. A regression test that it does not
        // depend on the parent → child convention of the descriptor order.
        let entries = vec![entry("dir1\\a.txt", false), entry("dir2\\b.txt", false)];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(
            top_names,
            vec![PathBuf::from("dir1"), PathBuf::from("dir2")]
        );
    }

    #[test]
    fn same_path_children_without_parent_descriptors_split_into_buckets() {
        // Two same-name folders without parent descriptors (exactly the same rel_path reappears)
        // are also split into separate buckets, so nothing is overwritten at materialization.
        let entries = vec![entry("dir\\a.txt", false), entry("dir\\a.txt", false)];
        let (bucket_of, top_names) = assign_buckets(&entries);
        assert_eq!(bucket_of, vec![0, 1]);
        assert_eq!(top_names, vec![PathBuf::from("dir"), PathBuf::from("dir")]);
    }
}
