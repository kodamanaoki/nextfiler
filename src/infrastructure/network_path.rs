//! The Win32 backend that decides, without I/O, whether a path is across the network (#1374).
//!
//! The concrete implementation of [`NetworkPathProbe`]. A UNC path is decided by the shape of the
//! string alone, and a drive letter by `GetDriveTypeW`. The icon fetch mode "simple for network
//! paths only" uses this decision.

use crate::application::icon_tuning::NetworkPathProbe;
use std::path::Path;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::HSTRING;

/// The value `GetDriveTypeW` returns for a "network drive".
///
/// `DRIVE_REMOTE` of the windows crate sits under the `Win32_System_WindowsProgramming` feature,
/// and enabling that whole feature just for this one constant would grow what is built. The value
/// is fixed by the public Win32 ABI (`winbase.h`), so it is placed here.
const DRIVE_REMOTE: u32 = 4;

/// The Win32 network path decision.
///
/// # Why there is no cache
///
/// `GetDriveTypeW` only looks up the mount information and involves no real I/O. The measurement
/// against the NAS of this development machine (`L:` = `\\NAS\Share`) is **0.02ms** (the same right
/// after an 8-second idle), five orders of magnitude from the 2,984ms that `SHGetFileInfoW` takes
/// cold. A cache would leave a stale decision behind when `net use` reassigns a drive or a drive is
/// attached or detached (#661), so **not having one is a choice made from the measured result**.
#[derive(Debug, Default)]
pub struct Win32NetworkPathProbe;

/// Drops the extended long-path prefix (`\\?\` / `\\.\`) and reports that fact if it was UNC.
///
/// Reading `\\?\C:\work` as "UNC because it starts with `\\`" makes a **local fixed disk treated
/// as a network one**. The app does not build this form today, but unless the decision absorbs it,
/// things break silently the moment `\\?\` is introduced in the future (the long path support of
/// #1327 is a candidate).
fn strip_extended_prefix(text: &str) -> (&str, bool) {
    for prefix in [r"\\?\", r"\\.\"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            // `\\?\UNC\server\share` is the extended notation of UNC.
            if let Some(unc) = rest
                .strip_prefix("UNC\\")
                .or_else(|| rest.strip_prefix("unc\\"))
            {
                return (unc, true);
            }
            return (rest, false);
        }
    }
    (text, false)
}

/// Whether `path` is across the network (no I/O).
pub fn is_network_path(path: &Path) -> bool {
    classify(&path.to_string_lossy(), |letter| {
        let root = HSTRING::from(format!("{letter}:\\"));
        // SAFETY: `root` is null-terminated UTF-16. `GetDriveTypeW` only returns a type value even
        // on failure, and shows no dialog for a drive that is not attached or not ready.
        unsafe { GetDriveTypeW(&root) }
    })
}

/// The decision rule itself. Only the fetch of the drive type is split out as an argument.
///
/// **This seam exists for the tests.** Machines other than this development machine (CI
/// included) have no mapped network drive, and a test that calls `is_network_path` directly can
/// only pass `C:` (= `DRIVE_FIXED`). That means removing the "look at the drive type" guard
/// altogether leaves every test green — it actually slipped through mutation verification. By
/// making the fetch of the type replaceable, the rule itself is moved into the unit under test
/// (the same shape as #1625).
fn classify(text: &str, drive_type: impl Fn(char) -> u32) -> bool {
    let (text, forced_unc) = strip_extended_prefix(text);
    if forced_unc {
        return true;
    }
    // A plain UNC path (`\\server\share`). **WSL's `\\wsl.localhost` is included too** — 9P also
    // goes through another process, and letting the shell touch it causes a mount (#658). Given the
    // mode's promise of "do not go touch the real entity", there is no reason to exclude it.
    if text.starts_with(r"\\") || text.starts_with("//") {
        return true;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return drive_type(bytes[0] as char) == DRIVE_REMOTE;
    }
    // Relative paths, shell parsing names (`::{GUID}`) and cloud URLs are outside the decision. The
    // first two cannot be decided from the name as network or not, and a cloud URL already does
    // not hand over a real path on another route (`is_virtual`).
    false
}

impl NetworkPathProbe for Win32NetworkPathProbe {
    fn is_network(&self, path: &Path) -> bool {
        is_network_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    const DRIVE_FIXED: u32 = 3;

    /// Imitates an environment where only `Z:` is a mapped network drive.
    ///
    /// It is used to measure **the drive-type guard itself**, independent of the NAS (`L:`) of this
    /// development machine or the configuration of CI.
    fn fake_drive_type(letter: char) -> u32 {
        if letter.eq_ignore_ascii_case(&'z') {
            DRIVE_REMOTE
        } else {
            DRIVE_FIXED
        }
    }

    fn classified(text: &str) -> bool {
        classify(text, fake_drive_type)
    }

    /// UNC is decided by the shape of the string alone (the server is not queried).
    #[test]
    fn unc_paths_are_network() {
        let probed = RefCell::new(Vec::new());
        for p in [
            r"\\server\share",
            r"\\server\share\deep\a.txt",
            r"\\NAS\Share\pic",
            r"\\wsl.localhost\Ubuntu\home",
        ] {
            assert!(
                classify(p, |letter| {
                    probed.borrow_mut().push(letter);
                    DRIVE_FIXED
                }),
                "{p}"
            );
        }
        assert!(
            probed.borrow().is_empty(),
            "UNC must not look up the drive type (it would wrongly pass the 1st character of the server name)"
        );
    }

    /// A mapped network drive is decided by its type. **This is the body of the drive-type
    /// guard**, and it covers both sides (remote / fixed) regardless of the drive configuration of
    /// a real machine.
    #[test]
    fn a_mapped_network_drive_is_network_and_a_fixed_one_is_not() {
        for p in [r"Z:\", "Z:", r"z:\work\a.txt"] {
            assert!(classified(p), "{p}");
        }
        for p in [r"C:\", r"C:\Windows\notepad.exe", "d:"] {
            assert!(!classified(p), "{p}");
        }
    }

    /// The extended long-path prefix is dropped before the decision. Reading `\\?\C:\work` as UNC
    /// makes a local fixed disk wholly treated as a network one.
    #[test]
    fn extended_prefixes_are_stripped_before_the_unc_check() {
        assert!(!classified(r"\\?\C:\work"));
        assert!(classified(r"\\?\Z:\work"));
        assert!(classified(r"\\?\UNC\server\share"));
    }

    /// A path that cannot name a volume is not regarded as network.
    #[test]
    fn paths_without_a_volume_are_not_network() {
        for p in [
            r"folder\file.txt",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "gdrive://abc123",
            "https://contoso.sharepoint.com/sites/Team",
            "",
        ] {
            assert!(!classified(p), "{p}");
        }
    }

    /// The public API goes through the same rule (a check of the wiring: fixing `classify` alone
    /// takes effect). It is the only test that goes through the real `GetDriveTypeW`, and uses only
    /// `C:`, which CI always has.
    #[test]
    fn the_public_entry_point_shares_the_rule() {
        assert!(!is_network_path(&PathBuf::from(r"C:\Windows")));
        assert!(is_network_path(&PathBuf::from(r"\\server\share")));
    }
}
