//! Enumeration of the volume labels of local drives (the `/$label` of #1461).
//!
//! For each drive letter of `GetLogicalDrives`, it looks at the type and fetches the label with
//! `GetVolumeInformationW` for local ones only. It is called on the UI thread when `/$` is
//! committed, and not on every keystroke.
//!
//! - **Network drives are excluded.** Getting the label touches the share, and on an unreachable
//!   NAS it stops the UI thread for tens of seconds (47 seconds at worst on the development
//!   machine's `L:`). The type check (`GetDriveTypeW`) involves no I/O, so it is looked at first.
//! - **subst drives are excluded.** They return the label of the underlying volume as it is, so
//!   letters with the same label as `C:` would appear and `/$` would always give "Several drives
//!   have the volume label …".
//! - Removable drives and CDs with no media are made to fail immediately under
//!   `SEM_FAILCRITICALERRORS` and are dropped from the list without showing "Please insert a
//!   disk".

use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
use windows::core::HSTRING;

/// Values of `GetDriveTypeW` (the public ABI of `winbase.h`; placed here without adding a feature,
/// for the same reason that [`network_path`](super::network_path) hardcodes `DRIVE_REMOTE`).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// One enumerated local volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVolume {
    /// The root (in the `"E:\\"` form).
    pub root: String,
    /// The volume label (empty if there is none).
    pub label: String,
}

/// Returns the volume labels of local drives in ascending order of drive letter.
pub fn local_volumes() -> Vec<LocalVolume> {
    // SAFETY: Takes no arguments and only returns a bit mask.
    let mask = unsafe { GetLogicalDrives() };
    super::drives_root_filesystem::with_fail_critical_errors(|| {
        select_volumes(
            mask,
            |root| {
                let root = HSTRING::from(root);
                // SAFETY: `root` is null-terminated UTF-16. Even on failure it only returns a type
                // value.
                unsafe { GetDriveTypeW(&root) }
            },
            |letter| super::dos_device::subst_target(letter).is_some(),
            volume_label,
        )
    })
}

/// The volume label of `root`. `None` if it cannot be obtained (no media, etc.).
fn volume_label(root: &str) -> Option<String> {
    let root = HSTRING::from(root);
    let mut name = [0u16; 261];
    // SAFETY: `root` is null-terminated UTF-16, and `name` is a MAX_PATH+1 destination. The other
    //         outputs are not needed.
    unsafe { GetVolumeInformationW(&root, Some(&mut name), None, None, None, None) }.ok()?;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..len]))
}

/// The enumeration rules. The queries to the OS are received as arguments so that the rules alone
/// can be tested (CI has neither network drives nor subst drives, and a test with the real API
/// cannot pass through the exclusion branches).
///
/// The type and subst checks are done **before getting the label** — because getting the label
/// itself touches the drive we want to exclude.
fn select_volumes(
    mask: u32,
    drive_type: impl Fn(&str) -> u32,
    is_subst: impl Fn(char) -> bool,
    label: impl Fn(&str) -> Option<String>,
) -> Vec<LocalVolume> {
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let root = format!("{letter}:\\");
            if !matches!(
                drive_type(&root),
                DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
            ) || is_subst(letter)
            {
                return None;
            }
            let label = label(&root)?;
            Some(LocalVolume { root, label })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn bit(letter: char) -> u32 {
        1 << (letter as u8 - b'A')
    }

    #[test]
    fn network_and_subst_drives_are_skipped_before_reading_labels() {
        let asked = RefCell::new(Vec::new());
        let mask = bit('C') | bit('E') | bit('L') | bit('S') | bit('D');
        let got = select_volumes(
            mask,
            |root| match &root[..1] {
                "L" => 4, // DRIVE_REMOTE
                "E" => DRIVE_REMOVABLE,
                "D" => DRIVE_CDROM,
                _ => DRIVE_FIXED,
            },
            |letter| letter == 'S',
            |root| {
                asked.borrow_mut().push(root.to_string());
                // D: has no media.
                (root != "D:\\").then(|| format!("vol-{}", &root[..1]))
            },
        );
        assert_eq!(
            got,
            vec![
                LocalVolume {
                    root: "C:\\".into(),
                    label: "vol-C".into()
                },
                LocalVolume {
                    root: "E:\\".into(),
                    label: "vol-E".into()
                },
            ]
        );
        // Network and subst drives do not go to fetch the label.
        assert_eq!(*asked.borrow(), vec!["C:\\", "D:\\", "E:\\"]);
    }

    /// Goes through the real API. `C:`, which CI always has, is in the list, and network drives are
    /// not.
    #[test]
    fn real_enumeration_contains_system_drive_and_no_network_drive() {
        let volumes = local_volumes();
        assert!(
            volumes.iter().any(|v| v.root.eq_ignore_ascii_case("C:\\")),
            "{volumes:?}"
        );
        for v in &volumes {
            let root = HSTRING::from(v.root.as_str());
            // SAFETY: Null-terminated UTF-16.
            assert_ne!(unsafe { GetDriveTypeW(&root) }, 4, "{v:?}");
        }
    }
}
