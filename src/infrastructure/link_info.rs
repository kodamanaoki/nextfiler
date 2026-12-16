//! Reads where a link points, the other names of a hard link (#3373) and the named streams (#3374),
//! for the Details tab.
//!
//! # Measurements (2026-12, Windows 11, NTFS)
//!
//! - `FindFirstFileNameW` returns every name of the file relative to the volume
//!   (`\dir\name`), including the one that was asked about. It does not follow links.
//! - Over SMB (`\\localhost\C$`) it fails with `ERROR_NOT_SUPPORTED`, while
//!   `FILE_STANDARD_INFO::NumberOfLinks` is still correct. Hence the count without names.
//! - An attributes-only open with `FILE_FLAG_OPEN_REPARSE_POINT` does not download a OneDrive
//!   placeholder.
//! - Following a link to a server that does not answer took 21 seconds, so it is a separate step
//!   ([`LinkInfoReader::target_state`]).
//! - `FindFirstStreamW` reads the streams of a link itself, not those of its target. It works over
//!   SMB and on a file another program holds exclusively, and does not download a OneDrive
//!   placeholder. A folder without streams fails with `ERROR_HANDLE_EOF`.
//!
//! The item can be the root of a drive without media (a row of the drive list), and a link can
//! point to one, so both methods keep Windows from asking the user to insert a disk.

use crate::domain::link::{
    HardLinks, LinkInfo, LinkInfoReader, LinkPointer, LinkTargetState, NamedStream, NamedStreams,
    PointerKind,
};
use crate::infrastructure::drives_root_filesystem::with_fail_critical_errors;
use crate::infrastructure::win32_path;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_HANDLE_EOF, ERROR_PATH_NOT_FOUND, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_INFO_BY_HANDLE_CLASS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO, FileAttributeTagInfo, FileStandardInfo,
    FindClose, FindFirstFileNameW, FindFirstStreamW, FindNextFileNameW, FindNextStreamW,
    FindStreamInfoStandard, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_DOS, VOLUME_NAME_GUID, VOLUME_NAME_NONE,
    WIN32_FIND_STREAM_DATA,
};
use windows::Win32::System::SystemServices::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};
use windows::core::{Owned, PCWSTR, PWSTR};

/// The length limit of a path in the `\\?\` form, in UTF-16 units.
const PATH_BUFFER: usize = 32_768;

/// The reader for the local machine and SMB shares.
pub struct NativeLinkInfoReader;

impl LinkInfoReader for NativeLinkInfoReader {
    fn read(&self, path: &Path) -> Option<LinkInfo> {
        with_fail_critical_errors(|| {
            let handle = open(path, FILE_FLAG_OPEN_REPARSE_POINT).ok()?;
            let info = LinkInfo {
                pointer: read_pointer(*handle, path),
                hard_links: read_hard_links(*handle, path),
                streams: read_streams(path),
            };
            (info != LinkInfo::default()).then_some(info)
        })
    }

    fn target_state(&self, path: &Path) -> LinkTargetState {
        match with_fail_critical_errors(|| open(path, FILE_FLAGS_AND_ATTRIBUTES(0))) {
            Ok(_) => LinkTargetState::Exists,
            Err(e)
                if e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                    || e.code() == ERROR_PATH_NOT_FOUND.to_hresult() =>
            {
                LinkTargetState::Missing
            }
            Err(_) => LinkTargetState::Unchecked,
        }
    }
}

/// Opens an item for its attributes only (folders too).
fn open(path: &Path, flags: FILE_FLAGS_AND_ATTRIBUTES) -> windows::core::Result<Owned<HANDLE>> {
    let wide = win32_path::existing_item_wide(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call, and the returned handle is owned by
    // the wrapper alone.
    unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | flags,
            None,
        )
        .map(|handle| Owned::new(handle))
    }
}

/// One fixed-size information class of an open item.
fn query<T: Default>(handle: HANDLE, class: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
    let mut value = T::default();
    // SAFETY: the buffer is `value` itself and its exact size is passed. The callers pair each
    // class with its own structure.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            class,
            &mut value as *mut T as *mut core::ffi::c_void,
            std::mem::size_of::<T>() as u32,
        )
    }
    .ok()?;
    Some(value)
}

/// The target of a symbolic link or a junction. Other reparse points (cloud placeholders, WOF,
/// AppExecLink, ...) are not links to the user, so they are `None`.
fn read_pointer(handle: HANDLE, path: &Path) -> Option<LinkPointer> {
    let tag: FILE_ATTRIBUTE_TAG_INFO = query(handle, FileAttributeTagInfo)?;
    let kind = match tag.ReparseTag {
        IO_REPARSE_TAG_SYMLINK => PointerKind::Symbolic,
        IO_REPARSE_TAG_MOUNT_POINT => PointerKind::Junction,
        _ => return None,
    };
    let target = std::fs::read_link(win32_path::existing_item_path(path)).ok()?;
    Some(LinkPointer {
        kind,
        target: displayed_target(target),
        state: None,
    })
}

/// Drops the `\\?\` of an absolute path, as std and Windows return it. A path on a volume GUID
/// (`\\?\Volume{GUID}\`) has no other spelling and stays as it is.
fn displayed_target(target: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    match target.components().next() {
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..)) =>
        {
            let units: Vec<u16> = target.as_os_str().encode_wide().collect();
            PathBuf::from(OsString::from_wide(&win32_path::strip_verbatim_prefix(
                &units,
            )))
        }
        _ => target,
    }
}

/// The names of a file that has two or more. Folders are left out: they cannot have hard links, and
/// some file systems report the number of subfolders there.
fn read_hard_links(handle: HANDLE, path: &Path) -> Option<HardLinks> {
    let standard: FILE_STANDARD_INFO = query(handle, FileStandardInfo)?;
    (standard.Directory == 0 && standard.NumberOfLinks > 1).then(|| HardLinks {
        count: standard.NumberOfLinks,
        other_names: read_other_names(handle, path),
    })
}

/// The other names as full paths, up to the limit. `None` if the file system cannot list them.
fn read_other_names(handle: HANDLE, path: &Path) -> Option<Vec<PathBuf>> {
    let wide = win32_path::existing_item_wide(path);
    let mut buffer = vec![0u16; PATH_BUFFER];
    let mut len = buffer.len() as u32;
    // SAFETY: `wide` is NUL-terminated, and `len` is the real length of `buffer`.
    let search = unsafe {
        FindFirstFileNameW(
            PCWSTR(wide.as_ptr()),
            0,
            &mut len,
            PWSTR(buffer.as_mut_ptr()),
        )
    }
    .ok()?;
    let search = FindHandle(search);

    // The names are relative to the volume. Where the volume is and which of the names is our own
    // both come from the path Windows resolves for the open item, because the path we hold may go
    // through a `subst` drive or a junction. A volume without a DOS path (no drive letter) is
    // spelled by its GUID.
    let own = final_path(handle, VOLUME_NAME_NONE)?;
    let full =
        final_path(handle, VOLUME_NAME_DOS).or_else(|| final_path(handle, VOLUME_NAME_GUID))?;
    let volume = full.strip_suffix(own.as_slice())?;

    let mut names = Vec::new();
    loop {
        let name = until_nul(&buffer);
        if name != own {
            names.push(name_on_volume(volume, name));
            if names.len() == HardLinks::MAX_OTHER_NAMES {
                break;
            }
        }
        len = buffer.len() as u32;
        // SAFETY: as above, and `search` is still open.
        let next = unsafe { FindNextFileNameW(search.0, &mut len, PWSTR(buffer.as_mut_ptr())) };
        if next.is_err() {
            break;
        }
    }
    Some(names)
}

/// The named streams of an item. `None` if it has none, or if they cannot be listed to the end (a
/// count that stops halfway would pass for the real one).
fn read_streams(path: &Path) -> Option<NamedStreams> {
    let wide = win32_path::existing_item_wide(path);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let buffer = &mut data as *mut WIN32_FIND_STREAM_DATA as *mut core::ffi::c_void;
    // SAFETY: `wide` is NUL-terminated, and `buffer` is the structure this information level fills.
    let search =
        unsafe { FindFirstStreamW(PCWSTR(wide.as_ptr()), FindStreamInfoStandard, buffer, None) }
            .ok()?;
    let search = FindHandle(search);

    let mut streams = NamedStreams {
        count: 0,
        listed: Vec::new(),
    };
    loop {
        if let Some(name) = stream_name(until_nul(&data.cStreamName)) {
            streams.count += 1;
            if streams.listed.len() < NamedStreams::MAX_LISTED {
                streams.listed.push(NamedStream {
                    name,
                    size: data.StreamSize.max(0) as u64,
                });
            }
        }
        let buffer = &mut data as *mut WIN32_FIND_STREAM_DATA as *mut core::ffi::c_void;
        // SAFETY: as above, and `search` is still open.
        match unsafe { FindNextStreamW(search.0, buffer) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => break,
            Err(_) => return None,
        }
    }
    (streams.count > 0).then_some(streams)
}

/// The name in `:name:$DATA`. `None` for the unnamed main stream (`::$DATA`).
fn stream_name(spelled: &[u16]) -> Option<String> {
    let name = spelled.split(|&u| u == u16::from(b':')).nth(1)?;
    (!name.is_empty()).then(|| String::from_utf16_lossy(name))
}

/// The full path of `name` (relative to the volume) on `volume` (in the `\\?\` form).
fn name_on_volume(volume: &[u16], name: &[u16]) -> PathBuf {
    displayed_target(PathBuf::from(OsString::from_wide(&[volume, name].concat())))
}

/// Closes a search handle (`FindClose`, not `CloseHandle`).
struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: the handle comes from `FindFirstFileNameW` or `FindFirstStreamW` and is closed only
        // here.
        let _ = unsafe { FindClose(self.0) };
    }
}

fn final_path(handle: HANDLE, form: GETFINALPATHNAMEBYHANDLE_FLAGS) -> Option<Vec<u16>> {
    let mut buffer = vec![0u16; PATH_BUFFER];
    // SAFETY: the handle is open, and the length comes from the slice.
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, form) } as usize;
    (len > 0 && len < buffer.len()).then(|| buffer[..len].to_vec())
}

fn until_nul(buffer: &[u16]) -> &[u16] {
    let end = buffer.iter().position(|&u| u == 0).unwrap_or(buffer.len());
    &buffer[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::links;

    fn read(path: &Path) -> Option<LinkInfo> {
        NativeLinkInfoReader.read(path)
    }

    /// A temporary folder by the spelling Windows resolves (`%TEMP%` may hold an 8.3 name).
    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let real = displayed_target(dir.path().canonicalize().expect("canonicalize"));
        (dir, real)
    }

    fn hard_links(root: &Path, count: usize) -> PathBuf {
        let first = root.join("0.txt");
        std::fs::write(&first, b"x").expect("write");
        for i in 1..count {
            std::fs::hard_link(&first, root.join(format!("{i}.txt"))).expect("hard link");
        }
        first
    }

    #[test]
    fn reads_every_other_name_of_a_hard_link() {
        let (_dir, root) = temp();
        let first = hard_links(&root, 3);
        let names = |path: &Path| {
            let links = read(path).and_then(|i| i.hard_links).expect("hard links");
            assert_eq!(links.count, 3);
            assert_eq!(links.unlisted(), 0);
            let mut names = links.other_names.expect("names");
            names.sort();
            names
        };
        assert_eq!(names(&first), [root.join("1.txt"), root.join("2.txt")]);

        // Reached through a junction, the names are still the real ones, without our own.
        let junction = root.join("j");
        links::make_junction(&junction, &root);
        assert_eq!(
            names(&junction.join("1.txt")),
            [root.join("0.txt"), root.join("2.txt")]
        );
    }

    #[test]
    fn other_names_stop_at_the_limit_and_report_the_rest() {
        let (_dir, root) = temp();
        // The name it is read by, the ones that are listed, and two more.
        let count = HardLinks::MAX_OTHER_NAMES + 3;
        let first = hard_links(&root, count);
        let links = read(&first).and_then(|i| i.hard_links).expect("hard links");
        assert_eq!(links.count as usize, count);
        assert_eq!(
            links.other_names.as_ref().map(Vec::len),
            Some(HardLinks::MAX_OTHER_NAMES)
        );
        assert_eq!(links.unlisted(), 2);
    }

    #[test]
    fn reads_the_names_under_a_path_over_max_path() {
        let (_dir, root) = temp();
        let deep = crate::tests::long_paths::deep_dir(&root);
        let first = hard_links(&deep, 2);
        let links = read(&first).and_then(|i| i.hard_links).expect("hard links");
        assert_eq!(links.other_names, Some(vec![deep.join("1.txt")]));
    }

    #[test]
    fn reads_the_stored_spelling_of_symlink_and_junction() {
        let (_dir, root) = temp();
        let real = root.join("real");
        std::fs::create_dir(&real).expect("dir");
        std::fs::write(real.join("a.txt"), b"x").expect("write");

        let junction = root.join("j");
        links::make_junction(&junction, &real);
        assert_eq!(
            read(&junction).and_then(|i| i.pointer),
            Some(LinkPointer {
                kind: PointerKind::Junction,
                target: real.clone(),
                state: None,
            })
        );

        for (name, target) in [
            ("rel", PathBuf::from(r"real\a.txt")),
            ("abs", real.join("a.txt")),
        ] {
            let link = root.join(name);
            if !links::try_file_symlink(&link, &target) {
                return;
            }
            let pointer = read(&link).and_then(|i| i.pointer).expect("pointer");
            assert_eq!(pointer.kind, PointerKind::Symbolic);
            assert_eq!(pointer.target, target);
        }
    }

    /// A volume without a drive letter has only the GUID form, where `\\?\` is part of the path.
    #[test]
    fn a_name_on_a_volume_guid_is_a_path_that_opens() {
        let (_dir, root) = temp();
        let first = hard_links(&root, 2);
        let handle = open(&first, FILE_FLAG_OPEN_REPARSE_POINT).expect("open");
        let own = final_path(*handle, VOLUME_NAME_NONE).expect("own name");
        let full = final_path(*handle, VOLUME_NAME_GUID).expect("GUID form");
        let volume = full.strip_suffix(own.as_slice()).expect("volume");
        let path = name_on_volume(volume, &own);
        assert!(
            path.to_string_lossy().starts_with(r"\\?\Volume{"),
            "{}",
            path.display()
        );
        assert_eq!(std::fs::read(&path).expect("read"), b"x");
    }

    #[test]
    fn a_mounted_volume_keeps_its_only_spelling() {
        let volume = PathBuf::from(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\");
        assert_eq!(displayed_target(volume.clone()), volume);
        assert_eq!(
            displayed_target(PathBuf::from(r"\\?\UNC\server\share\x")),
            PathBuf::from(r"\\server\share\x")
        );
    }

    #[test]
    fn a_missing_target_is_missing_and_other_errors_are_unchecked() {
        let (_dir, root) = temp();
        let real = root.join("real");
        std::fs::create_dir(&real).expect("dir");
        let junction = root.join("j");
        links::make_junction(&junction, &real);
        let state = |p: &Path| NativeLinkInfoReader.target_state(p);
        assert_eq!(state(&junction), LinkTargetState::Exists);
        std::fs::remove_dir(&real).expect("remove");
        assert_eq!(state(&junction), LinkTargetState::Missing);
        assert!(
            read(&junction).is_some_and(|i| i.pointer.is_some()),
            "a broken link still tells where it points"
        );

        // A link to itself: it is there, but cannot be resolved (ERROR_CANT_RESOLVE_FILENAME).
        let looped = root.join("loop");
        if links::try_file_symlink(&looped, &looped) {
            assert_eq!(state(&looped), LinkTargetState::Unchecked);
        }
    }

    fn write_stream(item: &Path, name: &str, body: &[u8]) {
        std::fs::write(format!("{}:{name}", item.display()), body).expect("write stream");
    }

    /// The listed streams as (name, size), sorted.
    fn listed(path: &Path) -> Vec<(String, u64)> {
        let streams = read(path).and_then(|i| i.streams).expect("streams");
        let mut listed: Vec<_> = streams
            .listed
            .into_iter()
            .map(|s| (s.name, s.size))
            .collect();
        listed.sort();
        listed
    }

    #[test]
    fn reads_the_named_streams_of_a_file_and_a_folder() {
        let (_dir, root) = temp();
        let deep = crate::tests::long_paths::deep_dir(&root);
        for parent in [&root, &deep] {
            let file = hard_links(parent, 1);
            write_stream(&file, "empty", b"");
            write_stream(&file, "note", b"hello");
            let expected = [("empty".to_string(), 0), ("note".to_string(), 5)];
            assert_eq!(listed(&file), expected, "the main stream is left out");
        }

        let folder = root.join("folder");
        std::fs::create_dir(&folder).expect("dir");
        write_stream(&folder, "on folder", b"abc");
        assert_eq!(listed(&folder), [("on folder".to_string(), 3)]);
    }

    #[test]
    fn streams_stop_at_the_limit_and_report_the_rest() {
        let (_dir, root) = temp();
        let file = hard_links(&root, 1);
        for i in 0..NamedStreams::MAX_LISTED {
            write_stream(&file, &format!("s{i}"), b"x");
        }
        let streams = || read(&file).and_then(|i| i.streams).expect("streams");
        assert_eq!(streams().listed.len(), NamedStreams::MAX_LISTED);
        assert_eq!(streams().unlisted(), 0);
        write_stream(&file, "more1", b"x");
        write_stream(&file, "more2", b"x");
        assert_eq!(streams().count, NamedStreams::MAX_LISTED + 2);
        assert_eq!(streams().listed.len(), NamedStreams::MAX_LISTED);
        assert_eq!(streams().unlisted(), 2);
    }

    #[test]
    fn a_link_tells_its_own_streams_not_those_of_the_target() {
        let (_dir, root) = temp();
        let real = root.join("real");
        std::fs::create_dir(&real).expect("dir");
        write_stream(&real, "note", b"hello");
        let junction = root.join("j");
        links::make_junction(&junction, &real);
        let info = read(&junction).expect("a junction");
        assert!(info.pointer.is_some());
        assert_eq!(info.streams, None);

        let file = hard_links(&root, 1);
        write_stream(&file, "note", b"hello");
        let link = root.join("link");
        if links::try_file_symlink(&link, &file) {
            assert_eq!(read(&link).expect("a link").streams, None);
        }
    }

    #[test]
    fn an_ordinary_item_has_no_link_info() {
        let (_dir, root) = temp();
        let file = hard_links(&root, 1);
        assert_eq!(read(&file), None);
        assert_eq!(read(&root), None);
        assert_eq!(read(&root.join("nothing")), None);
    }
}
