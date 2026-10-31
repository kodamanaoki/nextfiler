//! Decides with the DACL "may this path be launched as administrator" (#1360 / review of PR #1629).
//!
//! # Why an absolute path is not enough
//!
//! [`resolve_program`](crate::infrastructure::process_launch::resolve_program) removes the current
//! directory from the search, but **being an absolute path is not a trust boundary**. `PATH`
//! ordinarily contains directories the user can rewrite. Measured (2026-08-14 / this development
//! machine):
//!
//! - `wt.exe` is **only on the user PATH**, and its real entity is
//!   `%LOCALAPPDATA%\Microsoft\WindowsApps\wt.exe` = a place where **the user has FullControl**.
//! - "It is safe if it is on the machine PATH (`HKLM`)" does not hold either — this machine's
//!   machine PATH contained `C:\home\bin\nodejs` and `C:\Users\<user>\AppData\Local\nvm`.
//!
//! So it cannot be decided by "which registry the `PATH` came from"; there is no choice but to
//! **look at the ACL of the resolved target itself**. If a real entity that a non-administrator can
//! replace is handed to `runas`, the user gives UAC consent to a different binary while believing
//! it is the terminal they intended (= a stepping stone for privilege elevation).
//!
//! # The decision
//!
//! For the target file and **every parent directory up to the root**, the following two are looked
//! at. If either one is missing, it is a hole.
//!
//! 1. **DACL**: there is no allow ACE that grants a permission leading to modification to anything
//!    other than [`TRUSTED_SIDS`].
//! 2. **Owner**: the owner itself is one of [`TRUSTED_SIDS`]. **An owner implicitly has `WRITE_DAC`
//!    whatever the DACL says**, so looking only at the DACL can be slipped past with the following
//!    move — rewrite the DACL of a directory and exe that one owns so that it looks like
//!    "Administrators only", pass 1, and just before the launch restore the DACL with the owner's
//!    authority and swap the contents (a point raised in the review of PR #1629).
//!
//! All the parents are looked at because, if `b` in `C:\a\b\pwsh.exe` can be recreated, the file's
//! own ACL has no meaning.
//!
//! # Limits (adopted knowingly)
//!
//! - **TOCTOU**: room remains for a swap between the decision and `ShellExecuteExW`. However, the
//!   attacker must already hold that user's authority at that point, and by "not using a writable
//!   place in the first place" the very place where something could be planted is eliminated.
//! - Only the DACL is used for the decision; following links and the integrity level (IL) are not
//!   looked at.
//! - It is **not applied** to non-elevated launch routes. Something running under the same user
//!   authority is merely swapped, which is not an elevation of privilege.

use std::path::Path;
use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
};
use windows::core::{PCWSTR, PWSTR};

/// Only these SIDs may hold modification rights. All are principals that **cannot be held
/// without being an administrator**.
///
/// - `S-1-5-32-544`: Administrators
/// - `S-1-5-18`: LocalSystem
/// - `S-1-5-80-956008885-…`: TrustedInstaller (Windows components are owned by this)
///
/// `CREATOR OWNER` (`S-1-3-0`) is not included. As an inherit-only ACE it is ignored
/// ([`INHERIT_ONLY_ACE_FLAG`]), but if it is present in a form that takes effect on the real
/// entity, it would depend on who the owner is.
const TRUSTED_SIDS: &[&str] = &[
    "S-1-5-32-544",
    "S-1-5-18",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// The `ACCESS_ALLOWED_ACE_TYPE` of `ACE_HEADER::AceType`. A deny ACE is no grounds for "writable",
/// so only allow ACEs are looked at.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;

/// The `INHERIT_ONLY_ACE` of `ACE_HEADER::AceFlags`. This ACE **does not take effect on the object
/// itself** (it is placed only to hand down to children), so it is excluded from the decision. The
/// `CREATOR OWNER` of `Program Files` falls under this, and without excluding it even an
/// administrator-only directory would be read as "writable".
const INHERIT_ONLY_ACE_FLAG: u8 = 0x08;

/// Rights with which **the element itself can be replaced** (common to files and directories).
///
/// With `DELETE` it can be deleted and put back. `WRITE_DAC` / `WRITE_OWNER` can rewrite the ACL
/// and make anything possible afterwards, so they are effectively the same.
const REPLACE_RIGHTS: u32 = 0x0001_0000      // DELETE
    | 0x0004_0000                            // WRITE_DAC
    | 0x0008_0000                            // WRITE_OWNER
    | 0x1000_0000; // GENERIC_ALL

/// Dangerous rights for **the executable itself** to be launched. Being able to overwrite its
/// contents is enough.
const LEAF_RIGHTS: u32 = REPLACE_RIGHTS
    | 0x0000_0002                            // FILE_WRITE_DATA
    | 0x0000_0004                            // FILE_APPEND_DATA
    | 0x4000_0000; // GENERIC_WRITE

/// Dangerous rights for **intermediate directories**.
///
/// `FILE_ADD_FILE` (`0x2`) / `FILE_ADD_SUBDIRECTORY` (`0x4`) must not be counted here. The default
/// ACL of `C:\` gives `Authenticated Users` "create folders", so counting it as dangerous would
/// make **every path untrustworthy** (in fact the first implementation rejected even System32).
/// What matters is whether an existing directory can be replaced, so what is looked at is "can the
/// element itself be deleted" ([`REPLACE_RIGHTS`]) and "can its children be deleted"
/// (`FILE_DELETE_CHILD` — it can bypass the child's own DACL).
const DIRECTORY_RIGHTS: u32 = REPLACE_RIGHTS | 0x0000_0040; // FILE_DELETE_CHILD

/// Whether `path` may be launched as administrator.
///
/// Looks at the file itself and every parent directory up to the root, and if **even one** can be
/// replaced by a non-administrator, `false`.
pub fn is_admin_only_writable(path: &Path) -> bool {
    first_untrusted(path).is_none()
}

/// The first untrusted element (the file itself or one of its parents). `None` if all are trusted.
///
/// It is split out because **where it failed** is needed more than the verdict itself (with
/// `is_admin_only_writable` merely returning false, one cannot tell whether it is rejecting
/// System32 or rejecting `%LOCALAPPDATA%` as intended).
pub fn first_untrusted(path: &Path) -> Option<std::path::PathBuf> {
    let mut current = Some(path);
    let mut leaf = true;
    while let Some(target) = current {
        let rights = if leaf { LEAF_RIGHTS } else { DIRECTORY_RIGHTS };
        match element_verdict(target, rights) {
            Some(verdict) if verdict.is_trusted() => {}
            Some(verdict) => {
                log::warn!(
                    "elevation_trust: can be replaced by a non-administrator: {} (owner={} / DACL grants={})",
                    target.display(),
                    verdict.owner,
                    verdict.dacl_grants_non_admin
                );
                return Some(target.to_path_buf());
            }
            None => {
                // A real entity whose security information cannot be read is not used for elevation
                // (falls to the safe side).
                log::warn!(
                    "elevation_trust: cannot read the security information: {}",
                    target.display()
                );
                return Some(target.to_path_buf());
            }
        }
        leaf = false;
        current = target.parent();
    }
    None
}

/// The material for deciding on one path element. **Both the owner and the DACL** are needed.
#[derive(Debug)]
struct ElementVerdict {
    /// The SID string of the owner (empty if it cannot be read).
    owner: String,
    /// Whether the DACL grants dangerous rights to anything other than [`TRUSTED_SIDS`].
    dacl_grants_non_admin: bool,
}

impl ElementVerdict {
    /// The owner is a trusted principal, and the DACL grants no dangerous rights to a
    /// non-administrator.
    ///
    /// The crux of this decision is that **it can reject on the owner alone**. An owner implicitly
    /// has `WRITE_DAC` regardless of the DACL, so even if the DACL looks clean it can be written
    /// back afterwards.
    fn is_trusted(&self) -> bool {
        is_trusted(&self.owner) && !self.dacl_grants_non_admin
    }
}

/// Reads the owner and the DACL of `path` in one call. `None` if they cannot be read.
fn element_verdict(path: &Path, rights: u32) -> Option<ElementVerdict> {
    let wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `wide` is NUL-terminated and stays alive during the call. `psd` is allocated only on
    //         success, and is always freed with `LocalFree` before leaving this function. `owner` /
    //         `dacl` point inside `psd`, so they are not freed individually.
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        if status != ERROR_SUCCESS {
            return None;
        }

        let owner = sid_to_string(owner);

        // A NULL DACL = full access for everyone (not protected).
        let Some(dacl) = dacl.as_ref() else {
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            return Some(ElementVerdict {
                owner,
                dacl_grants_non_admin: true,
            });
        };

        let mut dacl_grants_non_admin = false;
        for index in 0..dacl.AceCount as u32 {
            let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl, index, &mut ace).is_err() {
                continue;
            }
            let header = &*(ace as *const ACE_HEADER);
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                continue;
            }
            if header.AceFlags & INHERIT_ONLY_ACE_FLAG != 0 {
                continue;
            }
            let allowed = &*(ace as *const ACCESS_ALLOWED_ACE);
            if allowed.Mask & rights == 0 {
                continue;
            }
            let sid = PSID(&raw const allowed.SidStart as *mut std::ffi::c_void);
            if !is_trusted(&sid_to_string(sid)) {
                dacl_grants_non_admin = true;
                break;
            }
        }

        let _ = LocalFree(Some(HLOCAL(psd.0)));
        Some(ElementVerdict {
            owner,
            dacl_grants_non_admin,
        })
    }
}

/// Whether the SID string is one of [`TRUSTED_SIDS`]. A SID that could not be read is not trusted.
fn is_trusted(sid: &str) -> bool {
    !sid.is_empty() && TRUSTED_SIDS.contains(&sid)
}

/// Turns a SID into a string in the `S-1-5-…` form. On failure, an empty string (= it falls to the
/// untrusted side).
fn sid_to_string(sid: PSID) -> String {
    let mut raw = PWSTR::null();
    // SAFETY: `sid` points at a valid SID inside the DACL. `raw` is allocated only on success, and
    // is freed on the spot.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut raw).is_err() || raw.is_null() {
            return String::new();
        }
        let text = raw.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut _)));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real entities in the system directory can be replaced only by an administrator. If this
    /// becomes `false`, even the last bastion of the elevated terminal (`powershell.exe`) falls, so
    /// this is **the reference point of this decision**.
    #[test]
    fn system32_binaries_are_admin_only() {
        let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
        assert!(cmd.is_file(), "premise: {} exists", cmd.display());
        assert_eq!(
            first_untrusted(cmd),
            None,
            "the real entity in System32 is judged untrustworthy (the element that failed is shown above)"
        );
    }

    /// Pins down **why the rights looked at differ between an intermediate directory and the file
    /// at the end**.
    ///
    /// The default ACL of `C:\` gives `Authenticated Users` "create folders"
    /// (`FILE_ADD_SUBDIRECTORY` = the same bit as `FILE_APPEND_DATA`). If it is looked at with the
    /// same mask as the leaf, `C:\` becomes "replaceable" and **every path under it becomes
    /// untrustworthy** (the first implementation rejected even System32 because of this). Whether
    /// an existing directory can be replaced is decided by other rights, so it is not counted for
    /// directories.
    #[test]
    fn directories_and_files_are_judged_by_different_rights() {
        let root = Path::new(r"C:\");
        assert!(
            !element_verdict(root, DIRECTORY_RIGHTS)
                .expect("security information of C:\\")
                .dacl_grants_non_admin,
            "the root is judged replaceable (every path under it becomes untrustworthy)"
        );
        assert!(
            element_verdict(root, LEAF_RIGHTS)
                .expect("security information of C:\\")
                .dacl_grants_non_admin,
            "if this difference does not appear, there is no point in separating the two masks"
        );
    }

    /// **An owner implicitly has `WRITE_DAC` whatever the DACL says** (review of PR #1629).
    ///
    /// If the DACL of an exe one owns is rewritten to look like "Administrators only", the DACL
    /// check passes, but the owner can restore the DACL just before the launch and swap the
    /// contents. Pins down here that **it is rejected on the owner even when the DACL is clean** —
    /// without this one test, all the other tests would stay green even if the owner lookup were
    /// removed.
    #[test]
    fn a_clean_dacl_does_not_save_a_file_owned_by_the_user() {
        let dir = tempfile::TempDir::new().expect("temporary directory");
        let exe = dir.path().join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("write");

        // Cut inheritance and grant permission to Administrators only = on the DACL it looks
        // "administrator-only".
        let status = std::process::Command::new("icacls")
            .arg(&exe)
            .args(["/inheritance:r", "/grant", "*S-1-5-32-544:(F)"])
            .status()
            .expect("launching icacls");
        assert!(
            status.success(),
            "icacls failed (the material could not be built)"
        );

        let verdict = element_verdict(&exe, LEAF_RIGHTS).expect("security information");
        assert!(
            !verdict.dacl_grants_non_admin,
            "premise: it looks administrator-only on the DACL (if it does not, this test tries nothing)"
        );
        assert!(
            !is_trusted(&verdict.owner),
            "premise: the owner is the user themself (owner={})",
            verdict.owner
        );
        assert!(
            !verdict.is_trusted(),
            "it is trusted merely because the DACL is clean (the owner's implicit WRITE_DAC is not looked at)"
        );
    }

    /// A place the user can create in (under `%TEMP%`) is not trusted. This confirms that **this
    /// decision actually rejects something**, and unless this goes green it would mean the same as
    /// "trust everything".
    #[test]
    fn user_writable_locations_are_rejected() {
        let dir = tempfile::TempDir::new().expect("temporary directory");
        let exe = dir.path().join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("write");
        assert!(
            !is_admin_only_writable(&exe),
            "a file the user themself created is judged trustworthy: {}",
            exe.display()
        );
    }

    /// If a parent can be rewritten, the file's own ACL has no meaning (it can be recreated). An
    /// implementation that looks only at the file misses this.
    #[test]
    fn a_writable_parent_makes_the_file_untrusted() {
        let dir = tempfile::TempDir::new().expect("temporary directory");
        let nested = dir.path().join("sub");
        std::fs::create_dir(&nested).expect("create");
        let exe = nested.join("planted.exe");
        std::fs::write(&exe, b"MZ").expect("write");
        assert!(!is_admin_only_writable(&exe));
    }

    /// A nonexistent path is "cannot be judged" = not trusted.
    #[test]
    fn unknown_paths_are_not_trusted() {
        assert!(!is_admin_only_writable(Path::new(
            r"C:\nextfiler-no-such-dir\no-such.exe"
        )));
    }

    /// The trusted principals are only those that can become administrator. If `Users`
    /// (`S-1-5-32-545`) or `Everyone` (`S-1-1-0`) slips in here, the decision spins idle.
    #[test]
    fn only_admin_level_principals_are_trusted() {
        assert!(is_trusted("S-1-5-32-544"), "Administrators");
        assert!(is_trusted("S-1-5-18"), "LocalSystem");
        for loose in ["S-1-5-32-545", "S-1-1-0", "S-1-5-11", "S-1-3-0", ""] {
            assert!(!is_trusted(loose), "{loose} must not be trusted");
        }
    }

    /// Prints which way the 3 real candidates fall under this decision (a means of reproducing the
    /// measurement of #1360).
    ///
    /// The answer changes with the environment (whether `wt.exe` is under the user or under Program
    /// Files, etc.), so no assert is placed. It is for a human to read with
    /// `cargo test --lib report_terminal_candidate_trust -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn report_terminal_candidate_trust() {
        use crate::infrastructure::process_launch::resolve_program;

        for name in ["wt.exe", "pwsh.exe", "powershell.exe"] {
            match resolve_program(name) {
                Some(resolved) => {
                    let path = std::path::PathBuf::from(&resolved);
                    match first_untrusted(&path) {
                        None => println!("{name:<16} trusted     {}", path.display()),
                        Some(bad) => println!(
                            "{name:<16} untrusted   {} (failed element: {})",
                            path.display(),
                            bad.display()
                        ),
                    }
                }
                None => println!("{name:<16} cannot be resolved"),
            }
        }
    }
}
