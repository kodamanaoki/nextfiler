//! Keeping a sparse file sparse through a local copy / move / duplicate (#3377).
//!
//! The shell's copy engine (`IFileOperation`) writes every byte of a sparse file, so the copy takes
//! its full size on disk (measured on Windows 11 26300 / NTFS: a 200 MB sparse file with 1 MB of
//! data took 200 MB, both on the same volume and to `\\localhost\C$`). `CopyFile2` with
//! `COPY_FILE_ENABLE_SPARSE_COPY` keeps it sparse, but taking a file out of `IFileOperation`
//! would mean rebuilding the overwrite confirmation, elevation, progress, Undo capture and shell
//! notifications for it. So the copy stays with the shell, and **the holes are punched back into
//! the destination after each item** (the owner's decision in #3377):
//!
//! 1. Before an item is carried ([`snapshot`], from `Pre{Copy,Move}Item`), note the ranges the
//!    source has allocated. **It must be before** — in a move to another volume the source is
//!    already gone when `PostMoveItem` arrives (measured).
//! 2. After it is carried ([`restore_holes`], from `Post{Copy,Move}Item`), mark the destination
//!    sparse and zero every gap between those ranges. `FSCTL_SET_ZERO_DATA` on a sparse file
//!    deallocates the clusters, and the gaps read as zeros in the source anyway, so the contents
//!    do not change.
//!
//! The destination takes its full size while the shell writes it, and stays that way when the
//! holes cannot be punched back (a FAT32 / exFAT destination, one written through UAC elevation,
//! one another process holds open, a read-only one: the copy engine carries the read-only
//! attribute over, and the attribute is not taken off to punch). The contents are right in every
//! case, so the failure is only logged (the owner's decision).
//!
//! # Zeroing must never hit data
//!
//! A gap is zeroed only if it was a gap **when the bytes were copied**. Ranges noted before the
//! copy would be stale if the source were written in between, and the modification time does
//! not tell — a writer can keep it (`SetFileTime` with `0xFFFF_FFFF`; review P2 of PR#3432). So
//! the source is **held open without write sharing from the note until the item has arrived**
//! ([`HeldSource`]): nobody can open it for writing in between, and a source someone already
//! has open for writing cannot be held, so it is not noted at all. The shell can still read it,
//! and delete it at the end of a move (delete sharing is granted).
//!
//! The destination is then punched only when its size and modification time equal the note (it
//! is the copy of that source), through a handle without write sharing, and, when the source is
//! still there (a copy), only in the gaps it has both before and after.

use std::io;
use std::path::Path;
use windows::Win32::Foundation::{ERROR_MORE_DATA, FILETIME, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, GetFileAttributesW, GetFileInformationByHandle,
    GetVolumeInformationByHandleW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FILE_ALLOCATED_RANGE_BUFFER, FILE_ZERO_DATA_INFORMATION, FSCTL_QUERY_ALLOCATED_RANGES,
    FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA,
};
use windows::core::{Owned, PCWSTR};

/// `FILE_SUPPORTS_SPARSE_FILES` (the file-system flag of `GetVolumeInformation*`).
const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x40;

/// What a sparse source looked like before it was carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SparseSnapshot {
    /// The logical size.
    pub(crate) len: u64,
    /// The modification time (`FILETIME` as one number).
    pub(crate) modified: u64,
    /// The allocated ranges as `(offset, length)`, in ascending order.
    pub(crate) allocated: Vec<(u64, u64)>,
}

/// A sparse source noted before it is carried, **held open without write sharing** until the
/// holes have been punched into its copy (see the module documentation). Dropping it lets go.
pub(crate) struct HeldSource {
    pub(crate) snapshot: SparseSnapshot,
    _handle: Owned<HANDLE>,
}

/// Why [`restore_holes`] left a destination as it was (for the log only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Untouched {
    /// Already sparse — a move within a volume is a rename and keeps the file as it was.
    AlreadySparse,
    /// The destination volume has no sparse files (FAT32 / exFAT, …).
    Unsupported,
    /// The source changed after it was noted, or the destination is not the copy of the noted
    /// source (another size or modification time).
    Changed,
    /// Not a plain file (a folder or a link).
    NotAFile,
}

/// Notes the allocated ranges of `path` once and lets it go (see [`hold`]).
pub(crate) fn snapshot(path: &Path) -> Option<SparseSnapshot> {
    hold(path).map(|held| held.snapshot)
}

/// Notes the allocated ranges of `path` when it is a sparse file and keeps it open without
/// write sharing; `None` for anything else (a folder, a file without the sparse mark, one that
/// cannot be read, one another process has open for writing).
///
/// The attribute is read first so that an ordinary file costs a single `GetFileAttributesW` —
/// this runs for every item of a transfer, also on a NAS.
pub(crate) fn hold(path: &Path) -> Option<HeldSource> {
    let wide = crate::infrastructure::win32_path::existing_item_wide(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    let not_sparse_file = FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0;
    if attrs == INVALID_FILE_ATTRIBUTES
        || attrs & FILE_ATTRIBUTE_SPARSE_FILE.0 == 0
        || attrs & not_sparse_file != 0
    {
        return None;
    }
    // No write sharing: the ranges must stay what the copy reads (see the module documentation).
    let handle = open(&wide, GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_DELETE)
        .map_err(|e| log::info!("sparse: cannot hold the source {path:?}: {e}"))
        .ok()?;
    let info = file_info(*handle).ok()?;
    let len = info_len(&info);
    let allocated = allocated_ranges(*handle, len)
        .map_err(|e| log::warn!("sparse: cannot query the ranges of {path:?}: {e}"))
        .ok()?;
    Some(HeldSource {
        snapshot: SparseSnapshot {
            len,
            modified: filetime(info.ftLastWriteTime),
            allocated,
        },
        _handle: handle,
    })
}

/// Punches the holes of `before` back into `dest` (see the module documentation).
///
/// `after` is the source noted again after the copy, when it is still there; only the gaps both
/// have are punched, and a source that changed in between leaves `dest` alone.
///
/// A source without gaps (an empty file marked sparse, one with every range allocated) still
/// gives its copy the sparse mark (review P3 of PR#3432); there is just nothing to zero.
pub(crate) fn restore_holes(
    before: &SparseSnapshot,
    after: Option<&SparseSnapshot>,
    dest: &Path,
) -> io::Result<Result<(), Untouched>> {
    let mut holes = holes(&before.allocated, before.len);
    if let Some(after) = after {
        if (after.len, after.modified) != (before.len, before.modified) {
            return Ok(Err(Untouched::Changed));
        }
        holes = common(&holes, &self::holes(&after.allocated, after.len));
    }

    let wide = crate::infrastructure::win32_path::existing_item_wide(dest);
    // No write sharing: nobody may write into a gap between the check below and the zeroing.
    let handle = open(&wide, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ)?;
    // Keep the times the copy engine gave the destination: without this, zeroing makes the
    // modification time "now" (measured). `0xFFFF_FFFF` in both halves tells the file system not
    // to update that time for any operation through this handle.
    let keep = FILETIME {
        dwLowDateTime: u32::MAX,
        dwHighDateTime: u32::MAX,
    };
    // SAFETY: `handle` is open; `keep` outlives the call.
    unsafe { SetFileTime(*handle, None, Some(&keep), Some(&keep)) }?;

    let info = file_info(*handle)?;
    let attrs = info.dwFileAttributes;
    if attrs & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Ok(Err(Untouched::NotAFile));
    }
    if attrs & FILE_ATTRIBUTE_SPARSE_FILE.0 != 0 {
        return Ok(Err(Untouched::AlreadySparse));
    }
    if (info_len(&info), filetime(info.ftLastWriteTime)) != (before.len, before.modified) {
        return Ok(Err(Untouched::Changed));
    }
    let mut fs_flags = 0u32;
    // SAFETY: `handle` is open; `fs_flags` outlives the call.
    unsafe { GetVolumeInformationByHandleW(*handle, None, None, None, Some(&mut fs_flags), None) }?;
    if fs_flags & FILE_SUPPORTS_SPARSE_FILES == 0 {
        return Ok(Err(Untouched::Unsupported));
    }

    let mut returned = 0u32;
    // SAFETY: `handle` is open. No input buffer means "set the sparse mark".
    unsafe {
        DeviceIoControl(
            *handle,
            FSCTL_SET_SPARSE,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }?;
    for (start, end) in holes {
        let zero = FILE_ZERO_DATA_INFORMATION {
            FileOffset: start as i64,
            BeyondFinalZero: end as i64,
        };
        // SAFETY: `handle` is open; `zero` outlives the call and its size is passed.
        unsafe {
            DeviceIoControl(
                *handle,
                FSCTL_SET_ZERO_DATA,
                Some(&zero as *const _ as *const core::ffi::c_void),
                std::mem::size_of::<FILE_ZERO_DATA_INFORMATION>() as u32,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }?;
    }
    Ok(Ok(()))
}

/// The gaps `[start, end)` that `allocated` (`(offset, length)`, ascending) leaves in a file of
/// `len` bytes.
pub(crate) fn holes(allocated: &[(u64, u64)], len: u64) -> Vec<(u64, u64)> {
    let mut holes = Vec::new();
    let mut pos = 0u64;
    for &(offset, length) in allocated {
        let offset = offset.min(len);
        if offset > pos {
            holes.push((pos, offset));
        }
        pos = pos.max(offset.saturating_add(length).min(len));
    }
    if len > pos {
        holes.push((pos, len));
    }
    holes
}

/// The parts that two lists of gaps (`[start, end)`, ascending, not overlapping) have in common.
pub(crate) fn common(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let start = a[i].0.max(b[j].0);
        let end = a[i].1.min(b[j].1);
        if start < end {
            out.push((start, end));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn open(
    wide: &[u16],
    access: u32,
    share: windows::Win32::Storage::FileSystem::FILE_SHARE_MODE,
) -> io::Result<Owned<HANDLE>> {
    // SAFETY: `wide` is NUL-terminated and outlives the call. The handle is owned by `Owned`, which
    // closes it once on every route (guide 1.10). A link is opened as itself so that its target is
    // never touched.
    unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access,
            share,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .map(|h| Owned::new(h))
    }
    .map_err(io::Error::from)
}

fn file_info(handle: HANDLE) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is open; `info` outlives the call.
    unsafe { GetFileInformationByHandle(handle, &mut info) }?;
    Ok(info)
}

fn info_len(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow)
}

fn filetime(ft: FILETIME) -> u64 {
    (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
}

/// `FSCTL_QUERY_ALLOCATED_RANGES` over the whole file, following `ERROR_MORE_DATA`.
fn allocated_ranges(handle: HANDLE, len: u64) -> io::Result<Vec<(u64, u64)>> {
    let mut ranges = Vec::new();
    let mut from = 0u64;
    let mut buf = vec![FILE_ALLOCATED_RANGE_BUFFER::default(); 512];
    while from < len {
        let query = FILE_ALLOCATED_RANGE_BUFFER {
            FileOffset: from as i64,
            Length: (len - from) as i64,
        };
        let mut returned = 0u32;
        // SAFETY: `handle` is open; `query` and `buf` outlive the call and their sizes are passed.
        let result = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_QUERY_ALLOCATED_RANGES,
                Some(&query as *const _ as *const core::ffi::c_void),
                std::mem::size_of::<FILE_ALLOCATED_RANGE_BUFFER>() as u32,
                Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
                (buf.len() * std::mem::size_of::<FILE_ALLOCATED_RANGE_BUFFER>()) as u32,
                Some(&mut returned),
                None,
            )
        };
        let more = match result {
            Ok(()) => false,
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => true,
            Err(e) => return Err(e.into()),
        };
        let count = returned as usize / std::mem::size_of::<FILE_ALLOCATED_RANGE_BUFFER>();
        ranges.extend(
            buf[..count]
                .iter()
                .map(|r| (r.FileOffset as u64, r.Length as u64)),
        );
        if !more {
            break;
        }
        match ranges.last() {
            // Continue after the last range returned. A call that returned nothing cannot advance,
            // and stopping with what was read would leave the rest to be taken for gaps (zeroed),
            // so the source is given up on. It only reaches the log.
            Some(&(offset, length)) if count > 0 => from = offset + length,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    Ok(ranges)
}
