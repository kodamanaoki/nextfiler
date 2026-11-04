//! Link creation on the local file system (symbolic link / hard link / junction; #1342).
//!
//! Hard links and symbolic links have straightforward APIs in `std::fs` /
//! `std::os::windows::fs`. The standard library has no API for junctions, so a
//! `REPARSE_DATA_BUFFER` (MountPoint form) is assembled by hand and written with
//! `FSCTL_SET_REPARSE_POINT`.

use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::link::LinkKind;
use crate::infrastructure::local_filesystem::validation;
use crate::infrastructure::win32_path;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
    FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows::core::PCWSTR;

/// Creates a link named `name` directly under `dest_dir` that points at `target`, and returns
/// the place where it was actually created.
pub fn create_link(
    dest_dir: &Path,
    name: &str,
    target: &Path,
    kind: LinkKind,
) -> Result<PathBuf, AppError> {
    validation::validate_new_file_name(name)?;
    // Normalize at the entry point, as the other crud operations do (see `crud::create_file`).
    let dest_dir = crate::domain::virtual_path::normalize_path_buf(dest_dir);
    let link_path = dest_dir.join(name);

    match kind {
        LinkKind::Hard => {
            std::fs::hard_link(target, &link_path).map_err(classify_link_error)?;
            Ok(link_path)
        }
        LinkKind::Symbolic { relative } => {
            // `metadata` fails for a dangling target (one with no real entity). In that case, do
            // not make it an error; create it as a symbolic link for a file.
            let is_dir = std::fs::metadata(target)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            let spelling = if relative {
                crate::domain::link::relative_link_target(&dest_dir, target)
                    .unwrap_or_else(|| target.to_path_buf())
            } else {
                target.to_path_buf()
            };
            let result = if is_dir {
                std::os::windows::fs::symlink_dir(&spelling, &link_path)
            } else {
                std::os::windows::fs::symlink_file(&spelling, &link_path)
            };
            result.map_err(classify_link_error)?;
            Ok(link_path)
        }
        LinkKind::Junction => {
            create_junction(&link_path, target)?;
            Ok(link_path)
        }
    }
}

/// Classifies a `std::io::Error` into a dedicated [`AppError`] only when the cause is known.
/// Anything else is returned as [`AppError::Io`].
pub(crate) fn classify_link_error(e: std::io::Error) -> AppError {
    match e.raw_os_error() {
        // ERROR_PRIVILEGE_NOT_HELD: no privilege to create a symbolic link.
        Some(1314) => AppError::LinkPrivilegeRequired,
        // ERROR_NOT_SAME_DEVICE: the source and the destination of a hard link are on different
        // volumes.
        Some(17) => AppError::HardLinkAcrossVolumes,
        _ => AppError::Io(e),
    }
}

/// Whether `target` is a UNC path (`\\server\share\...` / `\\?\UNC\server\share\...`).
/// A junction cannot point at a network path, so it is rejected here before creation.
fn is_unc(target: &Path) -> bool {
    matches!(
        target.components().next(),
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Creates a directory junction.
///
/// Steps: (1) create an empty folder as the container, (2) open it with
/// `FILE_FLAG_OPEN_REPARSE_POINT`, (3) assemble the `REPARSE_DATA_BUFFER` (MountPoint form),
/// (4) write it with `FSCTL_SET_REPARSE_POINT`. If any of (2) to (4) fails, the container created
/// in (1) is removed before the error is returned (to prevent only an empty folder from being
/// left behind).
///
/// Removing the container can fail too (an inheritable ACE that does not give DELETE on the
/// container, another process holding a handle to the container, and so on). Then the empty folder
/// stays at `link_path` and blocks the place where the caller's "overwrite" rollback would put the
/// existing item back (#2359; the caller reports that it could not restore with
/// `LinkReplaceKeptAside`). What is returned is the original failure as it was, and the fact that
/// the folder was left is written to the log.
fn create_junction(link_path: &Path, target: &Path) -> Result<(), AppError> {
    if is_unc(target) {
        return Err(AppError::Io(
            ErrorDetail::key("error-detail-junction-network")
                .into_io(std::io::ErrorKind::Unsupported),
        ));
    }

    std::fs::create_dir(link_path).map_err(AppError::Io)?;

    let result = write_mount_point(link_path, target);
    if let Err(e) = result {
        if let Err(cleanup) = std::fs::remove_dir(link_path) {
            log::warn!(
                "could not remove the junction container and an empty folder was left: {}: {cleanup} (creation failure: {e})",
                link_path.display()
            );
        }
        return Err(e);
    }
    Ok(())
}

/// Writes a MountPoint reparse point that points at `target` into `link_path`, which already
/// exists as an empty folder.
fn write_mount_point(link_path: &Path, target: &Path) -> Result<(), AppError> {
    let buf = build_mount_point_reparse_buffer(target);
    let path_wide = win32_path::file_api_wide(link_path);

    let handle = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| classify_link_error(e.into()))?;

    let outcome = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buf.as_ptr() as *const core::ffi::c_void),
            buf.len() as u32,
            None,
            0,
            None,
            None,
        )
    };
    // SAFETY: `handle` is the valid handle returned by the preceding `CreateFileW`, and it is not
    // used on any route afterwards, so it is always closed here.
    let _ = unsafe { CloseHandle(handle) };

    outcome.map_err(|e| classify_link_error(e.into()))
}

/// Returns the UTF-16 representation of `target` with the `\\?\` prefix stripped (without NUL
/// termination).
fn target_wide_units(target: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    win32_path::strip_verbatim_prefix(&units)
}

/// Assembles a `REPARSE_DATA_BUFFER` of the `IO_REPARSE_TAG_MOUNT_POINT` form as a byte sequence.
///
/// Layout (all little-endian):
/// `ReparseTag: u32` / `ReparseDataLength: u16` / `Reserved: u16` /
/// `SubstituteNameOffset: u16` / `SubstituteNameLength: u16` /
/// `PrintNameOffset: u16` / `PrintNameLength: u16` / `PathBuffer`.
///
/// `PathBuffer` is `SubstituteName` (`\??\` + absolute target + NUL) followed by `PrintName`
/// (absolute target + NUL). The offsets / lengths point at the string length in bytes, not
/// including the NUL (`PrintNameOffset` is right after the NUL of `SubstituteName`).
fn build_mount_point_reparse_buffer(target: &Path) -> Vec<u8> {
    let target_units = target_wide_units(target);

    let mut substitute: Vec<u16> = vec![b'\\' as u16, b'?' as u16, b'?' as u16, b'\\' as u16];
    substitute.extend_from_slice(&target_units);
    let substitute_name_length = (substitute.len() * 2) as u16;

    let print_name = target_units;
    let print_name_length = (print_name.len() * 2) as u16;

    let mut path_buffer: Vec<u8> =
        Vec::with_capacity((substitute.len() + print_name.len() + 2) * 2);
    for unit in &substitute {
        path_buffer.extend_from_slice(&unit.to_le_bytes());
    }
    path_buffer.extend_from_slice(&0u16.to_le_bytes()); // NUL of SubstituteName
    for unit in &print_name {
        path_buffer.extend_from_slice(&unit.to_le_bytes());
    }
    path_buffer.extend_from_slice(&0u16.to_le_bytes()); // NUL of PrintName

    let substitute_name_offset: u16 = 0;
    let print_name_offset: u16 = substitute_name_length + 2; // skips over the NUL

    // `ReparseDataLength` is the size of the MountPointReparseBuffer itself, not including the
    // header (the 8 bytes of ReparseTag/ReparseDataLength/Reserved): the 4 u16 fields (8 bytes) +
    // the byte count of PathBuffer.
    let reparse_data_length: u16 = 8 + path_buffer.len() as u16;

    let mut buf = Vec::with_capacity(16 + path_buffer.len());
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&reparse_data_length.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&substitute_name_offset.to_le_bytes());
    buf.extend_from_slice(&substitute_name_length.to_le_bytes());
    buf.extend_from_slice(&print_name_offset.to_le_bytes());
    buf.extend_from_slice(&print_name_length.to_le_bytes());
    buf.extend_from_slice(&path_buffer);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_junction_points_at_the_target_and_is_a_reparse_point() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).expect("target dir");
        std::fs::write(target.join("inner.txt"), b"hi").expect("inner file");

        let link =
            create_link(dir.path(), "j", &target, LinkKind::Junction).expect("create junction");

        assert!(
            crate::tests::links::is_reparse_point(&link),
            "the created item is not a reparse point: {}",
            link.display()
        );
        let names: Vec<_> = std::fs::read_dir(&link)
            .expect("the link target can be enumerated through read_dir")
            .map(|e| e.expect("dir entry").file_name())
            .collect();
        assert!(
            names.iter().any(|n| n == "inner.txt"),
            "the contents of the link target do not appear in the enumeration: {names:?}"
        );

        std::fs::remove_dir(&link).expect("deleting the junction itself");
        assert!(
            target.is_dir(),
            "removing the link removed the link target along with it"
        );
        assert!(
            target.join("inner.txt").exists(),
            "removing the link removed the contents of the link target"
        );
    }

    #[test]
    fn a_hard_link_shares_the_content() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("a.txt");
        std::fs::write(&target, b"hello").expect("write target");

        let link =
            create_link(dir.path(), "b.txt", &target, LinkKind::Hard).expect("create hard link");

        assert_eq!(std::fs::read(&link).expect("read via link"), b"hello");
        std::fs::write(&link, b"world").expect("write via link");
        assert_eq!(
            std::fs::read(&target).expect("read via original"),
            b"world",
            "a write through the hard link is not visible in the original file"
        );
    }

    #[test]
    fn a_relative_symlink_stores_the_relative_spelling() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        std::fs::create_dir(&src_dir).expect("src dir");
        std::fs::create_dir(&dst_dir).expect("dst dir");
        let target = src_dir.join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        match create_link(
            &dst_dir,
            "a.txt",
            &target,
            LinkKind::Symbolic { relative: true },
        ) {
            Ok(link) => {
                let spelling = std::fs::read_link(&link).expect("read_link");
                assert_eq!(spelling, Path::new("..").join("src").join("a.txt"));
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: an environment where symbolic links cannot be created");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn an_absolute_symlink_stores_the_absolute_spelling() {
        let dir = tempfile::tempdir().expect("temp dir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        std::fs::create_dir(&src_dir).expect("src dir");
        std::fs::create_dir(&dst_dir).expect("dst dir");
        let target = src_dir.join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        match create_link(
            &dst_dir,
            "a.txt",
            &target,
            LinkKind::Symbolic { relative: false },
        ) {
            Ok(link) => {
                let spelling = std::fs::read_link(&link).expect("read_link");
                assert_eq!(spelling, target);
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: an environment where symbolic links cannot be created");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn a_symbolic_link_to_a_directory_is_a_directory_link() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target_dir");
        std::fs::create_dir(&target).expect("target dir");

        match create_link(
            dir.path(),
            "link_dir",
            &target,
            LinkKind::Symbolic { relative: false },
        ) {
            Ok(link) => {
                assert!(std::fs::read_link(&link).is_ok());
                assert!(
                    std::fs::symlink_metadata(&link)
                        .expect("symlink_metadata")
                        .file_type()
                        .is_symlink(),
                    "the created item is not a symbolic link"
                );
                assert!(
                    std::fs::metadata(&link)
                        .expect("metadata (following)")
                        .is_dir(),
                    "it cannot be followed as a directory symbolic link"
                );
            }
            Err(AppError::LinkPrivilegeRequired) => {
                eprintln!("skip: an environment where directory symbolic links cannot be created");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn link_errors_are_classified_by_os_code() {
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(1314)),
            AppError::LinkPrivilegeRequired
        ));
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(17)),
            AppError::HardLinkAcrossVolumes
        ));
        assert!(matches!(
            classify_link_error(std::io::Error::from_raw_os_error(2)),
            AppError::Io(_)
        ));
    }

    #[test]
    fn create_link_refuses_an_invalid_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("a.txt");
        std::fs::write(&target, b"hi").expect("write target");

        let result = create_link(dir.path(), "a?b", &target, LinkKind::Hard);
        assert!(result.is_err(), "an invalid name did not become an error");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("read_dir").count(),
            1,
            "something was created on disk even though the name validation was passed"
        );
    }

    #[test]
    fn a_failed_junction_leaves_no_empty_container() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = Path::new(r"\\server\share\x");

        let result = create_link(dir.path(), "j", target, LinkKind::Junction);
        assert!(
            result.is_err(),
            "a junction to a UNC target did not become an error"
        );
        assert!(
            !dir.path().join("j").exists(),
            "an empty folder was left although it failed"
        );
    }
}
