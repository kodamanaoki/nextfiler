//! Resolution of the parallel-execution key of the local file system (#1475).
//!
//! For the design and its grounds, see the section "Conclusion of #1475" in
//! `docs/dev/architecture/job_queue_visibility.md`. Here only the main points are repeated, as
//! the implementation.
//!
//! - **Check whether it is a network path first** ([`is_network_path`]).
//! - For a network path, normalize it to UNC and then take `\\server\share`
//!   ([`ResourceKey::Share`]).
//! - If it is not a network path, resolve it as a local volume ([`ResourceKey::Volume`]; a drive
//!   letter is not used as a substitute — with `subst` or a mount point, the same entity can
//!   appear under a different letter).
//! - If neither can be resolved, fall to [`ResourceKey::All`] (the default that conflicts with
//!   every other key). Filling in with an empty key or a path string would lean toward mistaking
//!   the same entity for a different key and writing to the same device concurrently, so it
//!   always falls to the "safest (= serialized)" side.
//!
//! # Why the network check comes first
//!
//! `GetVolumeNameForVolumeMountPointW`, which [`acl::volume_guid_of`] uses, does not support the
//! volume management of SMB. If the local procedure is tried first on an assigned network drive
//! (`L:\dir`), the volume GUID cannot be obtained and the key falls to [`ResourceKey::All`]. Then
//! an operation on `L:\dir` and an operation on `\\server\share\dir` get **different keys although
//! they point at the same share**, and run concurrently (the very purpose of having keys is
//! lost). By doing the network check first and resolving a network drive after normalizing it to
//! UNC with [`WNetGetUniversalNameW`] / [`WNetGetConnectionW`], operations on the same share
//! converge on the same key.

use crate::domain::file_system::ResourceKey;
use crate::infrastructure::dos_device;
use crate::infrastructure::local_filesystem::acl;
use crate::infrastructure::network_drive::{self, DriveConnection, share_of};
use crate::infrastructure::network_path::is_network_path;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_MORE_DATA, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    UNIVERSAL_NAME_INFO_LEVEL, UNIVERSAL_NAME_INFOW, WNetGetUniversalNameW,
};
use windows::core::PCWSTR;

/// Resolves the parallel-execution key from `path`. If resolution fails, [`ResourceKey::All`].
///
/// **A relative path is not resolved.** `GetVolumePathNameW` resolves a relative path through the
/// process's current directory and returns "the volume the CWD is on now", regardless of where
/// the caller meant to point — that would build a key that is not necessarily the volume actually
/// touched, so such a path is rejected before the network check.
pub(crate) fn local_resource_key(path: &Path) -> ResourceKey {
    resolve(path, 0)
}

/// The upper limit for following a chain of `subst`. A chain like `X:` → `Y:` → `Z:` can be set
/// up, but anything deeper than this gives up on resolution and becomes `All` (cycles are not
/// chased).
const MAX_SUBST_HOPS: usize = 4;

fn resolve(path: &Path, hops: usize) -> ResourceKey {
    if is_network_path(path) {
        match unc_of(path).and_then(|unc| share_of(&unc)) {
            Some(share) => ResourceKey::Share(share.encode_utf16().collect()),
            None => ResourceKey::All,
        }
    } else if path.is_absolute() {
        match acl::volume_guid_of(path) {
            Some(guid) => ResourceKey::Volume(guid),
            // A `subst` drive is not a mount point of a volume, so `GetVolumePathNameW` fails.
            // Rewrite it to the path of the real entity and resolve again (on a real machine,
            // `X:` = `subst X: C:\tmp` fell to `All` and dropped out of parallelization. That is
            // the safe side, but it is the very first example the design document gives of the
            // same entity appearing under a different letter, so resolve whatever can be resolved).
            None if hops < MAX_SUBST_HOPS => match subst_target(path) {
                Some(real) => resolve(&real, hops + 1),
                None => ResourceKey::All,
            },
            None => ResourceKey::All,
        }
    } else {
        ResourceKey::All
    }
}

/// If the drive letter of `path` is a `subst`, returns the path rewritten to the real entity.
///
/// `QueryDosDeviceW("X:")` returns the form `\??\C:\tmp\dir` for a `subst` (the interpretation is
/// consolidated in [`dos_device::subst_target`]). The forms of a real volume
/// (`\Device\HarddiskVolumeN`) and of an assigned network drive (`\Device\LanmanRedirector\…`)
/// are not handled here — the former never gets here because `GetVolumePathNameW` succeeds, and
/// the latter is caught first by the network check.
fn subst_target(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    if !is_drive_letter(&text) {
        return None;
    }
    let real = dos_device::subst_target(text.chars().next()?)?;
    // Handle only a real entity that is a drive letter (as before; a UNC entity is not returned).
    let real = real.to_str()?;
    if !is_drive_letter(real) {
        return None;
    }
    // Append the `\a\b` of `X:\a\b` after the real entity. Directly under `X:` (`X:\`), it is the
    // real entity itself.
    let rest = text[2..].trim_start_matches(['\\', '/']);
    let mut joined = PathBuf::from(real);
    if !rest.is_empty() {
        joined.push(rest);
    }
    Some(joined)
}

/// Normalizes `path` to a UNC string (`\\server\share\...`). Returns `None` if it cannot be
/// normalized to UNC.
///
/// Resolving a mapped network drive (a drive letter) **can involve real I/O**
/// ([`WNetGetUniversalNameW`] / [`WNetGetConnectionW`]). The caller must call it on the
/// dispatcher thread — so the UI thread is not stalled. An input that points at UNC directly
/// (`\\server\share\...` or through the extended-length path prefix) is resolved by string
/// operations alone, and no API is called.
pub(crate) fn unc_of(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let text = raw.as_ref();

    // UNC through the extended-length path prefix (`\\?\UNC\server\share\...` /
    // `\\.\UNC\server\share\...`).
    for prefix in [r"\\?\UNC\", r"\\.\UNC\"] {
        if let Some(rest) = strip_prefix_ignore_case(text, prefix) {
            return Some(format!(r"\\{}", rest.replace('/', "\\")));
        }
    }

    // Plain UNC (`\\server\share\...`), or slash-separated (`//server/share/...`).
    if text.starts_with(r"\\") || text.starts_with("//") {
        return Some(text.replace('/', "\\"));
    }

    // A drive letter. It may be a mapped network drive (the branches up to here are called only
    // for inputs where `is_network_path` is true, so a local drive normally does not get here, but
    // to be safe a failure on the API side is treated as `None`).
    if is_drive_letter(text) {
        // An unconnected persistent assignment (`Unavailable`) is treated as unresolvable, as
        // before (the behavior is not changed).
        return universal_name_of(text).or_else(|| {
            match network_drive::drive_connection(text.chars().next()?) {
                DriveConnection::Connected(name) => Some(name),
                _ => None,
            }
        });
    }

    None
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len()
        && text.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

fn is_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Converts `path` (drive letter form) to UNC with `WNetGetUniversalNameW`.
fn universal_name_of(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    let mut size: u32 = 1024;
    // `UNIVERSAL_NAME_INFOW` has a pointer field and needs placement on an 8-byte boundary.
    // Alignment is not guaranteed for a `Vec<u8>`, so allocate in units of `u64` and cast to the
    // pointer (the same idea as `acl::build_acl` aligning to a DWORD boundary with a `Vec<u32>`).
    let mut buf: Vec<u64> = vec![0u64; size.div_ceil(8) as usize + 1];
    // SAFETY: `wide` is NUL-terminated. `buf` is the mutable buffer to write into, and the byte
    //         count is passed in `size`.
    let mut result = unsafe {
        WNetGetUniversalNameW(
            PCWSTR(wide.as_ptr()),
            UNIVERSAL_NAME_INFO_LEVEL,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            &mut size,
        )
    };
    if result == ERROR_MORE_DATA {
        buf = vec![0u64; size.div_ceil(8) as usize + 1];
        // SAFETY: Same as above. `size` is the required size returned by the previous call.
        result = unsafe {
            WNetGetUniversalNameW(
                PCWSTR(wide.as_ptr()),
                UNIVERSAL_NAME_INFO_LEVEL,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                &mut size,
            )
        };
    }
    if result != NO_ERROR {
        return None;
    }

    // SAFETY: `buf` is the region where the call above wrote a `UNIVERSAL_NAME_INFOW` at the
    //         start, and because it is allocated in units of `u64` it satisfies the alignment of
    //         the pointer field.
    let info = unsafe { &*(buf.as_ptr() as *const UNIVERSAL_NAME_INFOW) };
    if info.lpUniversalName.is_null() {
        return None;
    }
    // SAFETY: `lpUniversalName` is a NUL-terminated wide string that points inside `buf` (still
    //         alive).
    let wide_name = unsafe { info.lpUniversalName.as_wide() };
    Some(String::from_utf16_lossy(wide_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_of_keeps_server_and_share_only() {
        assert_eq!(
            share_of(r"\\server\share\a\b").as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(
            share_of(r"\\server\share").as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(share_of(r"\\server"), None);
        assert_eq!(
            share_of(r"\\SERVER\Share\x").as_deref(),
            Some(r"\\SERVER\Share")
        );
    }

    #[test]
    fn unc_of_normalizes_extended_and_forward_slash_forms() {
        assert_eq!(
            unc_of(Path::new(r"\\?\UNC\server\share\a")).as_deref(),
            Some(r"\\server\share\a")
        );
        assert_eq!(
            unc_of(Path::new("//server/share")).as_deref(),
            Some(r"\\server\share")
        );
        assert_eq!(unc_of(Path::new(r"\\.\UNC\s\t")).as_deref(), Some(r"\\s\t"));
    }

    /// Aliases that differ only in case also give the same volume GUID (because the API returns
    /// the same spelling).
    #[test]
    fn case_only_aliases_produce_the_same_text() {
        let lower = local_resource_key(Path::new(r"c:\windows"));
        let upper = local_resource_key(Path::new(r"C:\Windows"));
        let extended = local_resource_key(Path::new(r"\\?\C:\Windows"));

        let ResourceKey::Volume(lower_guid) = lower else {
            panic!("a local drive should be a Volume: {lower:?}");
        };
        let ResourceKey::Volume(upper_guid) = upper else {
            panic!("a local drive should be a Volume: {upper:?}");
        };
        let ResourceKey::Volume(extended_guid) = extended else {
            panic!("a local drive should be a Volume: {extended:?}");
        };

        assert_eq!(lower_guid, upper_guid);
        assert_eq!(lower_guid, extended_guid);
    }

    #[test]
    fn unresolvable_paths_fall_to_all() {
        assert!(matches!(
            local_resource_key(Path::new("relative\\x")),
            ResourceKey::All
        ));
        assert!(matches!(
            local_resource_key(Path::new("")),
            ResourceKey::All
        ));
    }

    /// A UNC path does not query the server name; the share is keyed by its spelling alone
    /// (#1475). `is_network_path` decides UNC by spelling alone and `unc_of` calls no API on a UNC
    /// input, so this passes in CI as well (an environment without network drives).
    #[test]
    fn an_unc_path_is_keyed_by_its_share() {
        let key = local_resource_key(Path::new(r"\\server\share\dir"));
        let ResourceKey::Share(share) = key else {
            panic!("a UNC path should be a Share: {key:?}");
        };
        assert_eq!(String::from_utf16_lossy(&share), r"\\server\share");
    }

    /// A `subst` set up only for the duration of a test (`DefineDosDeviceW`; no administrator
    /// rights needed). It is removed on Drop.
    struct TempSubst {
        letter: char,
    }

    impl TempSubst {
        fn new(target: &str) -> Option<Self> {
            use windows::Win32::Storage::FileSystem::{DefineDosDeviceW, GetLogicalDrives};
            use windows::core::HSTRING;
            // SAFETY: No arguments.
            let used = unsafe { GetLogicalDrives() };
            let letter = ('Q'..='Z').find(|c| used & (1 << (*c as u8 - b'A')) == 0)?;
            let device = HSTRING::from(format!("{letter}:"));
            // SAFETY: Both are NUL-terminated HSTRINGs.
            unsafe {
                DefineDosDeviceW(
                    windows::Win32::Storage::FileSystem::DEFINE_DOS_DEVICE_FLAGS(0),
                    &device,
                    &HSTRING::from(target),
                )
            }
            .ok()?;
            Some(Self { letter })
        }
    }

    impl Drop for TempSubst {
        fn drop(&mut self) {
            use windows::Win32::Storage::FileSystem::{DDD_REMOVE_DEFINITION, DefineDosDeviceW};
            use windows::core::{HSTRING, PCWSTR};
            let device = HSTRING::from(format!("{}:", self.letter));
            // SAFETY: `device` is NUL-terminated. Omitting the target (null) removes the current
            // definition.
            let _ = unsafe { DefineDosDeviceW(DDD_REMOVE_DEFINITION, &device, PCWSTR::null()) };
        }
    }

    /// A `subst` drive becomes the key of the volume of the real entity (in the in-app
    /// verification on 2026-09-13 it fell to `All`). `GetVolumePathNameW` does not resolve a
    /// `subst`, so it is rewritten to the real entity with `QueryDosDeviceW` and then resolved.
    #[test]
    fn a_subst_drive_resolves_to_the_volume_of_its_target() {
        let Some(subst) = TempSubst::new(r"C:\Windows") else {
            eprintln!("cannot measure: no free drive letter, or subst could not be set up");
            return;
        };
        let via_subst = local_resource_key(Path::new(&format!(r"{}:\System32", subst.letter)));
        let direct = local_resource_key(Path::new(r"C:\Windows\System32"));
        let (ResourceKey::Volume(a), ResourceKey::Volume(b)) = (&via_subst, &direct) else {
            panic!("both should be Volume: {via_subst:?} / {direct:?}");
        };
        assert_eq!(
            a, b,
            "through subst it should give the same volume GUID as the real entity"
        );
    }
}
