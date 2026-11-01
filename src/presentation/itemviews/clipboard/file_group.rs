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
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::{IStorage, StgCreateDocfile};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, STGM_CREATE, STGM_READWRITE,
    STGM_SHARE_EXCLUSIVE, TYMED_HGLOBAL, TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{OleGetClipboard, ReleaseStgMedium};
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FILEDESCRIPTORW,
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
pub fn materialize_clipboard_file_group() -> Option<MaterializedGroup> {
    let data = unsafe { OleGetClipboard() }.ok()?;
    let entries = read_descriptors(&data)?;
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
                && write_contents(&data, index, single, &dest);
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
