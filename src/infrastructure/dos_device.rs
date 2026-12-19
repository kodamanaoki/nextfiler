//! Assigning drive letters (equivalent to `subst`, #1414).
//!
//! A thin wrapper over `DefineDosDeviceW` / `QueryDosDeviceW`. Administrator rights are not
//! needed, and the call returns immediately (0ms measured), so it may be called from the UI
//! thread.
//!
//! **Defining the same letter again stacks on top** (measured: two entries, `\??\C:\Windows` and
//! `\??\C:\tmp\dir`). So the free check is made with both the bits of `GetLogicalDrives` and the
//! failure of `QueryDosDeviceW`, and is confirmed again right before [`mount`]. When removing, only
//! that one definition among the stacked ones is removed, with `DDD_EXACT_MATCH_ON_REMOVE`.
//!
//! Letters are case-insensitive, and a lowercase letter is read as its uppercase. Anything other
//! than a letter is invalid.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use thiserror::Error;
use windows::Win32::Storage::FileSystem::{
    DDD_EXACT_MATCH_ON_REMOVE, DDD_RAW_TARGET_PATH, DDD_REMOVE_DEFINITION, DEFINE_DOS_DEVICE_FLAGS,
    DefineDosDeviceW, GetLogicalDrives, QueryDosDeviceW,
};
use windows::core::PCWSTR;

use super::win32_path::strip_verbatim_prefix;

/// The receiving buffer of `QueryDosDeviceW` (in `u16` units). It provides for long targets.
const QUERY_BUF_LEN: usize = 32768;

/// A failure of [`mount`].
#[derive(Debug, Error)]
pub enum MountError {
    #[error("invalid drive letter: {0:?}")]
    InvalidLetter(char),
    #[error("drive letter {0}: is already in use")]
    LetterInUse(char),
    #[error("DefineDosDeviceW failed: {0}")]
    Os(windows::core::Error),
}

/// A failure of [`unmount`].
#[derive(Debug, Error)]
pub enum UnmountError {
    #[error("invalid drive letter: {0:?}")]
    InvalidLetter(char),
    #[error("drive letter is not defined")]
    NotMounted,
    #[error("drive letter is not a subst mapping")]
    NotSubst,
    #[error("DefineDosDeviceW failed: {0}")]
    Os(windows::core::Error),
}

/// Reads the raw first definition of `QueryDosDeviceW` as an ordinary path (a pure function).
///
/// `\??\C:\tmp\dir` → `C:\tmp\dir`, `\??\C:` → `C:\`, `\??\UNC\srv\share\x` →
/// `\\srv\share\x`. Anything that is not a subst, such as `\Device\...`, gives `None`.
pub fn parse_subst_target(raw: &str) -> Option<PathBuf> {
    let rest = raw.strip_prefix(r"\??\")?;
    if let Some(unc) = rest.strip_prefix(r"UNC\") {
        if unc.is_empty() {
            return None;
        }
        return Some(PathBuf::from(format!(r"\\{unc}")));
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 {
            return Some(PathBuf::from(format!(r"{rest}\")));
        }
        if bytes[2] == b'\\' {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

fn normalize_letter(letter: char) -> Option<char> {
    letter
        .is_ascii_alphabetic()
        .then(|| letter.to_ascii_uppercase())
}

fn device_name(letter: char) -> Vec<u16> {
    format!("{letter}:").encode_utf16().chain([0]).collect()
}

/// The current first definition (a raw string, not containing NUL). `None` if undefined or on
/// failure.
fn query_first_definition(letter: char) -> Option<Vec<u16>> {
    let device = device_name(letter);
    let mut buf = vec![0u16; QUERY_BUF_LEN];
    // SAFETY: `device` is the NUL-terminated `"X:"`. `buf` is the mutable buffer to write into.
    let len = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 {
        return None;
    }
    // What is returned is a NUL-separated sequence. The first one is the current mapping.
    let end = buf.iter().position(|&c| c == 0).unwrap_or(len);
    Some(buf[..end].to_vec())
}

/// If `letter:` is attached with `subst`, the path of its real entity. `None` if it is not a subst
/// or is undefined.
pub fn subst_target(letter: char) -> Option<PathBuf> {
    let letter = normalize_letter(letter)?;
    let raw = query_first_definition(letter)?;
    parse_subst_target(&OsString::from_wide(&raw).to_string_lossy())
}

/// Whether `letter:` is free. The logical drive bit is not set, and there is no DOS device
/// definition either.
pub fn is_letter_free(letter: char) -> bool {
    let Some(letter) = normalize_letter(letter) else {
        return false;
    };
    // SAFETY: no arguments.
    let used = unsafe { GetLogicalDrives() };
    used & (1 << (letter as u8 - b'A')) == 0 && query_first_definition(letter).is_none()
}

/// The free drive letters (ascending, `A..=Z`).
pub fn free_drive_letters() -> Vec<char> {
    ('A'..='Z').filter(|c| is_letter_free(*c)).collect()
}

/// Assigns `letter:` to the directory `target` (equivalent to `subst`).
///
/// If it is taken, nothing is touched and [`MountError::LetterInUse`] is returned. A `target` with
/// `\\?\` / `\\?\UNC\` is returned to the ordinary notation before being passed.
///
/// If `target` is on another `subst` drive, the chain is **resolved down to the real entity
/// before** attaching ([`resolve_subst_chain`]). A DOS device is a link in the namespace, and if
/// `M:` → `E:\sub` is attached, `M:` stays dependent on `E:`, and the moment `E:` is removed `M:`
/// also loses its destination (PR#2457 review P2). If it is attached to the real entity, removing
/// letters in any order does not affect the others.
pub fn mount(letter: char, target: &Path) -> Result<(), MountError> {
    let letter = normalize_letter(letter).ok_or(MountError::InvalidLetter(letter))?;
    if !is_letter_free(letter) {
        return Err(MountError::LetterInUse(letter));
    }
    let units: Vec<u16> = target.as_os_str().encode_wide().collect();
    let plain = PathBuf::from(OsString::from_wide(&strip_verbatim_prefix(&units)));
    let resolved = resolve_subst_chain(&plain);
    let mut wide: Vec<u16> = resolved.as_os_str().encode_wide().collect();
    wide.push(0);
    let device = device_name(letter);
    // SAFETY: both are NUL-terminated.
    unsafe {
        DefineDosDeviceW(
            DEFINE_DOS_DEVICE_FLAGS(0),
            PCWSTR(device.as_ptr()),
            PCWSTR(wide.as_ptr()),
        )
    }
    .map_err(MountError::Os)
}

/// The upper limit for following a `subst` chain (the same value as `resource_key`. Cycles are not
/// chased).
const MAX_SUBST_HOPS: usize = 4;

/// If `path` is on a `subst` drive, reads it as the path of its real entity (a chain is followed
/// down to the real entity). A non-subst drive, UNC, or a chain beyond the limit is returned as
/// the path at that point.
pub fn resolve_subst_chain(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SUBST_HOPS {
        match subst_target_of_path(&current) {
            Some(real) => current = real,
            None => break,
        }
    }
    current
}

/// If the `X:` of `X:\a\b` is a subst, `<real entity>\a\b`. `None` if it does not start with a
/// drive letter or is not a subst.
fn subst_target_of_path(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    if chars.next() != Some(':') {
        return None;
    }
    let mut joined = subst_target(letter)?;
    let rest = text[2..].trim_start_matches(['\\', '/']);
    if !rest.is_empty() {
        joined.push(rest);
    }
    Some(joined)
}

/// Removes the `subst` assignment of `letter:`. If it is not a subst (a real volume, a network
/// drive, etc.), nothing is touched and [`UnmountError::NotSubst`] is returned; if undefined,
/// [`UnmountError::NotMounted`].
pub fn unmount(letter: char) -> Result<(), UnmountError> {
    let letter = normalize_letter(letter).ok_or(UnmountError::InvalidLetter(letter))?;
    let mut raw = query_first_definition(letter).ok_or(UnmountError::NotMounted)?;
    // Whether it is a subst is decided by the same single rule as [`subst_target`] (= the UI's
    // listing condition). If anything starting with `\??\` passed, a definition for which the UI
    // shows no "Unmount", such as `\??\Volume{…}\`, could be removed through a command or a
    // message.
    if parse_subst_target(&OsString::from_wide(&raw).to_string_lossy()).is_none() {
        return Err(UnmountError::NotSubst);
    }
    raw.push(0);
    let device = device_name(letter);
    // SAFETY: both are NUL-terminated. The raw first definition is passed as it is, and only that
    // one is removed.
    unsafe {
        DefineDosDeviceW(
            DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE | DDD_RAW_TARGET_PATH,
            PCWSTR(device.as_ptr()),
            PCWSTR(raw.as_ptr()),
        )
    }
    .map_err(UnmountError::Os)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serializes the tests that attach letters **across the whole test run**. Guarding only the
    /// instant of attaching is not enough: if another test immediately re-attaches a letter that
    /// one test just removed, the former's assertion "undefined after removal" breaks.
    static LETTER_LOCK: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        LETTER_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a free letter and mounts it, and always removes it on Drop. The caller must hold
    /// [`serial`].
    struct Mounted(char);

    impl Mounted {
        fn new(target: &Path) -> Option<Self> {
            for letter in free_drive_letters().into_iter().rev() {
                if mount(letter, target).is_ok() {
                    return Some(Self(letter));
                }
            }
            None
        }
    }

    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = unmount(self.0);
        }
    }

    fn definition_count(letter: char) -> usize {
        let device = device_name(letter);
        let mut buf = vec![0u16; QUERY_BUF_LEN];
        // SAFETY: a NUL-terminated input and a buffer to write into.
        let len = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) } as usize;
        buf[..len]
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .count()
    }

    #[test]
    fn parse_subst_target_drive_unc_and_root() {
        let p = |s| parse_subst_target(s).map(|p| p.as_os_str().to_string_lossy().into_owned());
        assert_eq!(p(r"\??\C:\tmp\dir").as_deref(), Some(r"C:\tmp\dir"));
        assert_eq!(p(r"\??\C:").as_deref(), Some(r"C:\"));
        assert_eq!(p(r"\??\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(
            p(r"\??\UNC\localhost\C$\tmp").as_deref(),
            Some(r"\\localhost\C$\tmp")
        );
    }

    #[test]
    fn parse_subst_target_rejects_non_subst_forms() {
        assert_eq!(parse_subst_target(r"\Device\HarddiskVolume3"), None);
        assert_eq!(
            parse_subst_target(r"\Device\LanmanRedirector\;Z:000\srv\share"),
            None
        );
        assert_eq!(parse_subst_target(r"\??\Volume{1234}\"), None);
        assert_eq!(parse_subst_target(r"\??\UNC\"), None);
        assert_eq!(parse_subst_target(r"C:\tmp"), None);
        assert_eq!(parse_subst_target(""), None);
    }

    #[test]
    fn mount_then_unmount_roundtrip() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let Some(m) = Mounted::new(dir.path()) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        let letter = m.0;
        let target = subst_target(letter).expect("readable as a subst");
        assert_eq!(
            target.as_os_str().to_ascii_lowercase(),
            dir.path().as_os_str().to_ascii_lowercase()
        );
        std::fs::write(PathBuf::from(format!(r"{letter}:\hello.txt")), b"x").unwrap();
        assert!(dir.path().join("hello.txt").exists());
        unmount(letter).unwrap();
        assert!(is_letter_free(letter));
        assert!(matches!(unmount(letter), Err(UnmountError::NotMounted)));
    }

    /// The FAT32 check of #3375 asks the file system through an assigned letter too.
    ///
    /// Fails when: the volume query is made on the `subst` letter itself, where
    /// `GetVolumePathNameW` fails and the check is skipped (PR#3433 review P2).
    #[test]
    fn the_file_system_is_found_through_a_subst_letter() {
        use crate::infrastructure::local_filesystem::fat_limit::file_system_of;
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let real = file_system_of(dir.path()).expect("the temp folder has a file system");
        let Some(m) = Mounted::new(dir.path()) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        let through_letter = file_system_of(&PathBuf::from(format!(r"{}:\", m.0)));
        assert_eq!(through_letter.as_deref(), Some(real.as_str()));
    }

    #[test]
    fn mount_refuses_taken_letter() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let Some(m) = Mounted::new(dir.path()) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        assert_eq!(definition_count(m.0), 1);
        let err = mount(m.0, Path::new(r"C:\Windows")).unwrap_err();
        assert!(
            matches!(err, MountError::LetterInUse(c) if c == m.0),
            "{err:?}"
        );
        assert_eq!(definition_count(m.0), 1, "no definition was stacked");
        // A lowercase letter is treated as the same letter.
        let err = mount(m.0.to_ascii_lowercase(), Path::new(r"C:\Windows")).unwrap_err();
        assert!(matches!(err, MountError::LetterInUse(_)), "{err:?}");
    }

    #[test]
    fn unmount_refuses_non_subst() {
        let Ok(drive) = std::env::var("SystemDrive") else {
            return;
        };
        let letter = drive.chars().next().unwrap();
        assert!(matches!(unmount(letter), Err(UnmountError::NotSubst)));
        assert!(!is_letter_free(letter), "the system drive was not touched");
        assert!(subst_target(letter).is_none());
    }

    /// Attaching a folder on a subst resolves the chain down to the real entity before attaching
    /// (PR#2457 review P2). With `E:` → real entity and `M:` → `E:\sub`, `M:` survives removing
    /// `E:`. If attached without resolving, `M:` depends on `E:`, and the moment `E:` is removed
    /// `M:\` can no longer be opened.
    #[test]
    fn mount_resolves_a_subst_chain_to_the_real_folder() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("f.txt"), b"x").unwrap();
        let Some(outer) = Mounted::new(dir.path()) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        let Some(inner) = Mounted::new(Path::new(&format!(r"{}:\sub", outer.0))) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        let target = subst_target(inner.0).expect("readable as a subst");
        assert_eq!(
            target.as_os_str().to_ascii_lowercase(),
            dir.path().join("sub").as_os_str().to_ascii_lowercase(),
            "attached to the real entity, not to the outer letter"
        );
        unmount(outer.0).unwrap();
        assert!(
            Path::new(&format!(r"{}:\f.txt", inner.0)).exists(),
            "the inner one still opens after the outer one is removed"
        );
    }

    #[test]
    fn mount_long_target() {
        let _serial = serial();
        let dir = tempfile::tempdir().unwrap();
        let mut long = PathBuf::from(format!(r"\\?\{}", dir.path().display()));
        for _ in 0..6 {
            long.push("a".repeat(50));
        }
        std::fs::create_dir_all(&long).unwrap();
        std::fs::write(long.join("f.txt"), b"x").unwrap();
        assert!(long.as_os_str().len() > 260);
        let Some(m) = Mounted::new(&long) else {
            eprintln!("cannot measure because there is no free drive letter");
            return;
        };
        let names: Vec<_> = std::fs::read_dir(format!(r"{}:\", m.0))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("f.txt")]);
    }
}
