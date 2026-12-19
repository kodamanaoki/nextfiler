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
//! has open for writing cannot be held, so it is not noted at all. The shell can still read it.
//!
//! What is held must also be what the shell reads, at the same path:
//!
//! - **A copy** holds it without delete sharing as well, so neither the file nor a folder above
//!   it can be renamed away and replaced while it is held (measured: both are refused). The
//!   punch then relies on the note.
//! - **A move** has to grant delete sharing — the shell deletes the source at the end — so the
//!   path could be given another file (rename the held one away, put a replacement there; a
//!   sync tool that stages an update does that; review of PR#3432). The note then cannot tell
//!   what was carried, so the gaps are **read back through the destination handle** and the
//!   destination is left alone unless every one of them holds only zeros. That costs a read of
//!   the gaps, for moves of sparse files to another volume only.
//!
//! A destination that someone else still had open when it was to be punched is read back too,
//! whatever the transfer: the other opener may have written into a gap.
//!
//! The destination is punched only when its size and modification time equal the note (it is
//! the copy of that source), through a handle without write sharing, and, when the source is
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

/// How long a [`HeldSource`] may be shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// For a copy: no write and no delete sharing, so the path keeps pointing at this file.
    Copy,
    /// For a move: delete sharing, which the shell needs to delete the source at the end.
    Move,
}

/// Notes the allocated ranges of `path` once and lets it go (see [`hold`]).
pub(crate) fn snapshot(path: &Path) -> Option<SparseSnapshot> {
    hold(path, Hold::Move).map(|held| held.snapshot)
}

/// Notes the allocated ranges of `path` when it is a sparse file and keeps it open without
/// write sharing (see [`Hold`] for delete sharing); `None` for anything else (a folder, a file
/// without the sparse mark, one that cannot be read, one another process has open for writing
/// or, for a copy, for deleting).
///
/// The attribute is read first so that an ordinary file costs a single `GetFileAttributesW` —
/// this runs for every item of a transfer, also on a NAS.
pub(crate) fn hold(path: &Path, how: Hold) -> Option<HeldSource> {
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
    let share = match how {
        Hold::Copy => FILE_SHARE_READ,
        Hold::Move => FILE_SHARE_READ | FILE_SHARE_DELETE,
    };
    let handle = open(&wide, GENERIC_READ.0, share)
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
/// have are punched, and a source that changed in between leaves `dest` alone. Without it (a
/// move) the gaps are read back from `dest` first, and any byte that is not zero leaves `dest`
/// alone.
///
/// A source without gaps (an empty file marked sparse, one with every range allocated) still
/// gives its copy the sparse mark (review P3 of PR#3432); there is just nothing to zero.
pub(crate) fn restore_holes(
    before: &SparseSnapshot,
    after: Option<&SparseSnapshot>,
    dest: &Path,
) -> io::Result<Result<(), Untouched>> {
    restore_holes_waiting(before, after, dest, &mut || {
        std::thread::sleep(std::time::Duration::from_millis(100))
    })
}

/// [`restore_holes`] with the wait between the attempts to open `dest` given by the caller, so a
/// test can act at the moment the open has met a sharing violation instead of guessing the timing.
pub(crate) fn restore_holes_waiting(
    before: &SparseSnapshot,
    after: Option<&SparseSnapshot>,
    dest: &Path,
    wait: &mut dyn FnMut(),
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
    let (handle, waited) = open_dest(&wide, wait)?;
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
    // Before any read-back: on a volume without sparse files it could not lead to a punch
    // (review P3 of PR#3432).
    let mut fs_flags = 0u32;
    // SAFETY: `handle` is open; `fs_flags` outlives the call.
    unsafe { GetVolumeInformationByHandleW(*handle, None, None, None, Some(&mut fs_flags), None) }?;
    if fs_flags & FILE_SUPPORTS_SPARSE_FILES == 0 {
        return Ok(Err(Untouched::Unsupported));
    }
    // Read the gaps back when the note cannot vouch for the destination: a move (the source path
    // could have been given another file), or a destination someone else had open while it was
    // being opened here — a writer may have put data into a gap and kept the size and time
    // (review P2 of PR#3432).
    if (after.is_none() || waited) && !only_zeros(*handle, &holes)? {
        return Ok(Err(Untouched::Changed));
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

/// Opens the destination for punching, waiting briefly while someone else still has it open;
/// the flag tells whether it had to wait.
///
/// Right after the shell closes a destination on another volume, it can still be open elsewhere
/// for a moment: in the app, a copy to `\\localhost\C$` once got a sharing violation here
/// (measured) while the same copy had succeeded in two earlier runs. A short retry only on a
/// sharing violation; anything else, or a violation that lasts, leaves the file as copied. The
/// other opener may have been a writer, so a destination that had to be waited for is read back
/// before it is punched (see [`restore_holes`]).
fn open_dest(wide: &[u16], wait: &mut dyn FnMut()) -> io::Result<(Owned<HANDLE>, bool)> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ATTEMPTS: u32 = 10;
    let mut attempt = 1;
    loop {
        match open(wide, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ) {
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) && attempt < ATTEMPTS => {
                attempt += 1;
                wait();
            }
            result => return result.map(|handle| (handle, attempt > 1)),
        }
    }
}

fn file_info(handle: HANDLE) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is open; `info` outlives the call.
    unsafe { GetFileInformationByHandle(handle, &mut info) }?;
    Ok(info)
}

/// Whether every byte of `ranges` (`[start, end)`) in the file behind `handle` is zero.
fn only_zeros(handle: HANDLE, ranges: &[(u64, u64)]) -> io::Result<bool> {
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::FromRawHandle;
    // SAFETY: `handle` is an open file handle that outlives `file`; `ManuallyDrop` keeps `File`
    // from closing it (the `Owned` of the caller does).
    let file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(handle.0) });
    let mut buf = vec![0u8; 1024 * 1024];
    for &(start, end) in ranges {
        let mut pos = start;
        while pos < end {
            let want = ((end - pos) as usize).min(buf.len());
            let read = file.seek_read(&mut buf[..want], pos)?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if buf[..read].iter().any(|&b| b != 0) {
                return Ok(false);
            }
            pos += read as u64;
        }
    }
    Ok(true)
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
