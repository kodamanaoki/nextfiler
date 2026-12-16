//! Tests of how copy / move / duplicate change the ACL and the owner (#1476).
//!
//! NextFiler never touches the security descriptor and hands everything over to `CopyItem` /
//! `MoveItem` of `IFileOperation`. The result is therefore decided only by "what the OS decides",
//! and cannot be known by reading the code. Here material with ACEs actually planted is passed
//! through the real routes ([`transfer::copy_items`] / [`transfer::move_items`] /
//! [`transfer::duplicate_item`]), the destination's DACL is read back with Win32, and **the
//! measurement is pinned as the specification**.
//!
//! The accident goes in both directions. A move carries the explicit ACEs and the inheritance
//! block over as they are — **moving a private folder into a shared folder does not bring in the
//! shared side's permissions** (this is what Directory Opus warns about in its per-item
//! settings; #1338). Conversely a copy loses the block along with it and the destination's
//! inheritance is applied in full — **copying a private folder makes it public**. In both cases
//! "the file is carried over but only the permissions disagree", so it goes unnoticed until
//! someone actually touches it.
//!
//! ## How the material is made
//!
//! ACEs are **set** with `icacls` (for the same reason `crate::tests::links` uses `mklink` — it
//! can only be reproduced with a real security descriptor), and **judged** with the Win32 API.
//! The output string of icacls is not parsed (the display of account names depends on the locale
//! and the machine name). Every judgment compares SID strings and ACE flags, so it does not
//! depend on the environment.
//!
//! For the marks, **SIDs that do not appear naturally in this environment** are chosen. A SID
//! such as `BUILTIN\Users` is already in the inheritable ACEs of `%TEMP%`, so "the destination's
//! inheritance was applied" cannot be told apart from "it was there from the start".
//! [`Fixture::new`] checks that none of the 3 marks exists before planting them (this prevents
//! staying green while the material is not built as claimed; #1572).
//!
//! Most tests complete **within one local NTFS volume** (under the `TempDir`). The transfers
//! **across two local NTFS volumes** (#1589) need a second volume, named by the environment
//! variable [`SECOND_VOLUME_VAR`] (`tools/mount_test_volume.ps1` attaches a VHDX for it); without
//! it they are skipped, and the same-volume tests still run. Across volumes a move behaves like a
//! copy — the shell copies and deletes, so the explicit ACEs and the inheritance block are lost,
//! the opposite of a same-volume move.
//!
//! In addition, the marks are taken from well-known SIDs **other than** `BUILTIN\*`
//! (`S-1-5-32-*`). BUILTIN are machine-local aliases, and which of them exist differs by
//! environment — by measurement Windows 11 Home has no `Power Users` (`S-1-5-32-547`), and
//! `icacls` failed with "No mapping between account names and security IDs was done".
//! `S-1-1-0` / `S-1-5-6` / `S-1-5-19` are fixed values defined by the SID authority, so they
//! can be resolved on any Windows.

use super::*;
use crate::domain::acl::{AclAction, AclCarry, AclSnapshot};
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::process_launch::to_wide;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_PROTECTED,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
};
use windows::core::{PCWSTR, PWSTR};

/// The mark of the inheritable ACE placed on the source's parent folder (Everyone). It must not
/// be carried over to the destination.
const SRC_INHERITED_SID: &str = "S-1-1-0";
/// The mark of the inheritable ACE placed on the destination folder (NT AUTHORITY\\LOCAL
/// SERVICE). What should newly attach at the destination.
const DEST_INHERITED_SID: &str = "S-1-5-19";
/// The mark of the explicit (non-inherited) ACE attached directly to the item itself
/// (NT AUTHORITY\\SERVICE).
const EXPLICIT_SID: &str = "S-1-5-6";

/// `INHERITED_ACE` of `ACE_HEADER::AceFlags`. Whether this ACE came down from the parent.
/// The `INHERITED_ACE` of windows-rs does not match the type of `AceFlags` (`u8`), so it is held
/// as a local constant, as with `FILE_ATTRIBUTE_REPARSE_POINT` in `links.rs`.
const INHERITED_ACE_FLAG: u8 = 0x10;
/// `ACCESS_ALLOWED_ACE_TYPE` / `ACCESS_DENIED_ACE_TYPE` of `ACE_HEADER::AceType`.
/// Only these 2 kinds appear in a file's DACL, and the SID sits at the same position in both.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;
const ACCESS_DENIED_ACE_TYPE: u8 = 0x01;

/// One entry of a DACL. The contents of the permission (the access mask) are not looked at —
/// all we want to confirm here is "whose ACE remained / what it came down from", so the SID and
/// the inheritance flag are enough.
struct AceEntry {
    sid: String,
    inherited: bool,
}

/// The part of the security descriptor used for the tests.
struct FileSecurity {
    aces: Vec<AceEntry>,
    /// `SE_DACL_PROTECTED` (the inheritance block = the substance of a "private folder").
    protected: bool,
    /// The SID string of the owner.
    owner: String,
}

impl FileSecurity {
    fn ace(&self, sid: &str) -> Option<&AceEntry> {
        self.aces.iter().find(|a| a.sid == sid)
    }

    fn has(&self, sid: &str) -> bool {
        self.ace(sid).is_some()
    }

    /// Lets the whole DACL be read when an assert fails.
    fn dump(&self) -> String {
        let aces: Vec<String> = self
            .aces
            .iter()
            .map(|a| format!("{}{}", a.sid, if a.inherited { "(I)" } else { "" }))
            .collect();
        format!(
            "protected={} owner={} dacl=[{}]",
            self.protected,
            self.owner,
            aces.join(", ")
        )
    }
}

/// Turns a SID into a string of the form `S-1-5-32-546`. Used by both the judgment and the
/// assert messages.
///
/// # Safety
/// `sid` must point at a valid SID.
unsafe fn sid_to_string(sid: PSID) -> String {
    let mut raw = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(sid, &mut raw).expect("ConvertSidToStringSidW");
        let s = raw.to_string().expect("SID string");
        let _ = LocalFree(Some(HLOCAL(raw.0 as *mut std::ffi::c_void)));
        s
    }
}

/// Reads the security descriptor of a path.
fn read_security(path: &Path) -> FileSecurity {
    let wide = to_wide(path.as_os_str());
    let mut owner_sid = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut psd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: wide is already null-terminated. psd is allocated only on success and is
    // LocalFree'd at the end.
    unsafe {
        let status = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner_sid),
            None,
            Some(&mut dacl),
            None,
            &mut psd,
        );
        assert_eq!(
            status,
            ERROR_SUCCESS,
            "GetNamedSecurityInfoW failed: {} (code={})",
            path.display(),
            status.0
        );

        let mut control = 0u16;
        let mut revision = 0u32;
        GetSecurityDescriptorControl(psd, &mut control, &mut revision)
            .expect("GetSecurityDescriptorControl");
        let protected = control & SE_DACL_PROTECTED.0 != 0;

        let mut aces = Vec::new();
        if !dacl.is_null() {
            for i in 0..(*dacl).AceCount as u32 {
                let mut ace: *mut std::ffi::c_void = std::ptr::null_mut();
                GetAce(dacl, i, &mut ace).expect("GetAce");
                let header = &*(ace as *const ACE_HEADER);
                if header.AceType != ACCESS_ALLOWED_ACE_TYPE
                    && header.AceType != ACCESS_DENIED_ACE_TYPE
                {
                    continue;
                }
                // ALLOWED and DENIED have the same layout, so the SID position can be derived
                // from the type of either one.
                let allowed = ace as *const ACCESS_ALLOWED_ACE;
                let sid = PSID(&raw const (*allowed).SidStart as *mut std::ffi::c_void);
                aces.push(AceEntry {
                    sid: sid_to_string(sid),
                    inherited: header.AceFlags & INHERITED_ACE_FLAG != 0,
                });
            }
        }

        let owner = sid_to_string(owner_sid);
        let _ = LocalFree(Some(HLOCAL(psd.0)));

        FileSecurity {
            aces,
            protected,
            owner,
        }
    }
}

/// Runs `icacls`. A failure is an environment defect, so it panics (this prevents staying green
/// while the material is not built; #1572).
fn icacls(args: &[&str]) {
    let out = Command::new("icacls")
        .args(args)
        .output()
        .expect("failed to launch icacls");
    assert!(
        out.status.success(),
        "icacls {:?} failed: status={} stdout={} stderr={}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
}

/// Adds to a folder an inheritable ACE that "descends to what is under it".
fn grant_inheritable(dir: &Path, sid: &str) {
    icacls(&[
        &dir.to_string_lossy(),
        "/grant",
        &format!("*{sid}:(OI)(CI)(R)"),
    ]);
}

/// Adds an explicit (non-inherited) ACE to the item itself. An inheritance flag cannot be put on
/// a file.
fn grant_explicit(path: &Path, sid: &str) {
    let spec = if path.is_dir() {
        format!("*{sid}:(OI)(CI)(R)")
    } else {
        format!("*{sid}:(R)")
    };
    icacls(&[&path.to_string_lossy(), "/grant", &spec]);
}

/// Makes it a "private folder" with the inheritance blocked. Blocking alone also removes our own
/// ACE and the folder can no longer be touched afterward, so full access is left to CREATOR
/// OWNER (S-1-3-0).
fn make_private(dir: &Path) {
    icacls(&[
        &dir.to_string_lossy(),
        "/inheritance:r",
        "/grant",
        "*S-1-3-0:(OI)(CI)(F)",
    ]);
}

/// Makes the DACL **NULL** (= everyone has full access) and also blocks inheritance.
///
/// This is a state `icacls` cannot create, so it is built directly with Win32 — passing
/// `DACL_SECURITY_INFORMATION` to `SetNamedSecurityInfoW` with the DACL set to `None` gives a
/// NULL DACL (the side under test is the "reading" side, so even if the material is made with
/// the same API, it does not stand in for the judgment).
fn set_null_dacl(dir: &Path) {
    use windows::Win32::Security::Authorization::SetNamedSecurityInfoW;
    use windows::Win32::Security::PROTECTED_DACL_SECURITY_INFORMATION;

    let wide = to_wide(dir.as_os_str());
    // SAFETY: `wide` is NUL-terminated. Setting the DACL to `None` is exactly how a NULL DACL
    // is set.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
        )
    };
    assert_eq!(status, ERROR_SUCCESS, "cannot set a NULL DACL: {status:?}");
}

/// Prepares the source `src` and the destination `dest`, each with a different inheritable ACE.
struct Fixture {
    _temp: TempDir,
    src: PathBuf,
    dest: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().to_path_buf();
        let src = root.join("src");
        let dest = root.join("dest");
        std::fs::create_dir(&src).expect("src");
        std::fs::create_dir(&dest).expect("dest");

        // Check that the marks were not there originally. If they were, "the destination's
        // inheritance was applied" could not be told apart from "it was there from the start",
        // and the later asserts would lose their meaning.
        let before = read_security(&src);
        for sid in [SRC_INHERITED_SID, DEST_INHERITED_SID, EXPLICIT_SID] {
            assert!(
                !before.has(sid),
                "mark SID {sid} was in the DACL before planting (choose another mark): {}",
                before.dump()
            );
        }

        grant_inheritable(&src, SRC_INHERITED_SID);
        grant_inheritable(&dest, DEST_INHERITED_SID);
        Fixture {
            _temp: temp,
            src,
            dest,
        }
    }

    /// Creates in the source a file that received the parent's inheritable ACE.
    fn src_file(&self, name: &str) -> PathBuf {
        let path = self.src.join(name);
        std::fs::write(&path, b"payload").expect("src file");
        let sec = read_security(&path);
        assert!(
            sec.has(SRC_INHERITED_SID),
            "the source's inheritable ACE did not descend to the file: {}",
            sec.dump()
        );
        path
    }

    /// Creates in the source a folder (with 1 child) that received the parent's inheritable ACE.
    fn src_dir(&self, name: &str) -> PathBuf {
        let path = self.src.join(name);
        std::fs::create_dir(&path).expect("src dir");
        std::fs::write(path.join("child.txt"), b"payload").expect("child");
        path
    }
}

/// The NTFS file ID. If it is the same, "the same object was re-attached"; if it differs, "a new
/// object was created". It is the premise for whose decision the owner and the ACL are.
///
/// `std::os::windows::fs::MetadataExt::file_index` is unstable, so it is taken directly from
/// Win32.
fn file_id(path: &Path) -> u64 {
    let wide = to_wide(path.as_os_str());
    // SAFETY: wide is already null-terminated. The handle is always closed. Access rights of 0
    // allow only metadata queries, and do not collide with other handles even during a transfer.
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .unwrap_or_else(|e| panic!("CreateFileW: {} ({e})", path.display()));
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let result = GetFileInformationByHandle(handle, &mut info);
        let _ = CloseHandle(handle);
        result.expect("GetFileInformationByHandle");
        ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64
    }
}

// ------------------------------------------------------------------ copy

/// A copy creates a new object that has **only the destination's inheritance**. Neither the
/// source's inheritable ACE nor its explicit ACE is carried over.
#[test]
fn copy_applies_destination_inheritance_and_drops_source_aces() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let before = read_security(&src);
    assert!(
        before.has(EXPLICIT_SID) && !before.ace(EXPLICIT_SID).unwrap().inherited,
        "could not plant the explicit ACE: {}",
        before.dump()
    );

    transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the destination folder's inheritable ACE is not on the copy: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "the source's inheritable ACE was carried into the copy: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "the source's explicit ACE was carried into the copy: {}",
        after.dump()
    );
}

/// When a "private folder" with the inheritance blocked is copied, **the block is lost and the
/// destination's inheritance is applied in full**. It means that the moment it is copied into a
/// shared folder, the contents become readable with the shared side's permissions, so as an
/// accident this one is the more direct.
#[test]
fn copy_of_a_protected_folder_loses_the_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);
    let before = read_security(&src);
    assert!(
        before.protected && before.has(EXPLICIT_SID) && !before.has(SRC_INHERITED_SID),
        "could not create the private folder: {}",
        before.dump()
    );

    transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy of a private folder");

    let after = read_security(&fx.dest.join("private"));
    assert!(
        !after.protected,
        "the inheritance block is kept on the copy (measured: it is dropped): {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID),
        "the destination folder's inheritable ACE is not on the copy: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "the source's explicit ACE was carried into the copy: {}",
        after.dump()
    );

    // The child likewise ends up with only the destination's inheritance.
    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID) && !child.has(EXPLICIT_SID),
        "the child of the copy did not receive the destination's inheritance: {}",
        child.dump()
    );
}

/// A duplicate (a copy under another name into the same parent folder) is treated the same as a
/// copy.
#[test]
fn duplicate_applies_the_parents_inheritance_and_drops_explicit_aces() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::duplicate_item(&src, "b.txt", None, None)
        .1
        .expect("duplicate");

    let after = read_security(&fx.src.join("b.txt"));
    assert!(
        after.has(SRC_INHERITED_SID) && after.ace(SRC_INHERITED_SID).unwrap().inherited,
        "the parent folder's inheritable ACE is not on the duplicate: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "the original's explicit ACE was carried into the duplicate: {}",
        after.dump()
    );
}

// ------------------------------------------------------------------ move

/// A same-volume move **carries the explicit ACEs over as they are** and re-applies only the
/// inheritable ACEs from the destination's parent. It becomes a route by which an explicit ACE
/// that is too loose slips into a more restricted place.
#[test]
fn same_volume_move_carries_explicit_aces_and_reinherits_from_the_destination() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);

    transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the explicit ACE was not carried into the move destination (measured: it is carried): {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the destination folder's inheritable ACE was not re-applied at the move destination: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "the inheritable ACE taken over from the move source remains: {}",
        after.dump()
    );
}

/// When a "private folder" with the inheritance blocked is moved, **the block is carried along
/// and none of the destination's inheritance is applied**. Moving it into a shared folder does
/// not bring in the shared side's permissions — this is what Directory Opus warns about in its
/// per-item settings (#1338).
#[test]
fn same_volume_move_keeps_a_protected_folders_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move of a private folder");

    let after = read_security(&fx.dest.join("private"));
    assert!(
        after.protected,
        "the inheritance block was dropped at the move destination (measured: it is kept): {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "the destination folder's inheritable ACE is on a move destination that was blocked: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID),
        "the explicit ACE was not carried into the move destination: {}",
        after.dump()
    );
}

// -------------------------------------------------- object identity / owner

/// A copy creates a new object, and a same-volume move re-attaches the same object. The
/// difference in the ACL (a copy has only the destination's inheritance / a move carries the
/// explicit ACEs along) comes from this difference.
///
/// The owner stays the user who performed the operation on either route. **What happens when a
/// file owned by another user is transferred has not been measured** — changing the owner
/// (`icacls /setowner`) needs administrator rights, and the material cannot be built in this
/// verification environment.
#[test]
fn copy_creates_a_new_object_while_same_volume_move_keeps_the_same_one() {
    let _com = ComScope::new();
    let fx = Fixture::new();

    let copied_src = fx.src_file("c.txt");
    let copied_src_id = file_id(&copied_src);
    let owner_before = read_security(&copied_src).owner;
    transfer::copy_items(
        std::slice::from_ref(&copied_src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");
    let copied = fx.dest.join("c.txt");

    let moved_src = fx.src_file("m.txt");
    let moved_src_id = file_id(&moved_src);
    transfer::move_items(
        std::slice::from_ref(&moved_src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");
    let moved = fx.dest.join("m.txt");

    assert_ne!(
        file_id(&copied),
        copied_src_id,
        "the copy is the same object as the source"
    );
    assert_eq!(
        file_id(&moved),
        moved_src_id,
        "a same-volume move created a different object"
    );

    assert_eq!(
        read_security(&copied).owner,
        owner_before,
        "the owner of the copy differs from the user who performed the operation"
    );
    assert_eq!(
        read_security(&moved).owner,
        owner_before,
        "the owner of the move destination changed"
    );
}

// ------------------------------------------------------------ across volumes (#1589)

/// The environment variable that names a folder on a **second local NTFS volume** (#1589).
/// `tools/mount_test_volume.ps1` attaches a VHDX for it and prints the value to use.
const SECOND_VOLUME_VAR: &str = "NEXTFILER_TEST_SECOND_VOLUME";

/// Whether `dir` can serve as the second volume: it sits on a local volume that persists ACLs, it
/// is an existing folder, and that volume is not the one `reference` (the `TempDir` side) sits on.
///
/// The volume is looked up **before the folder is touched**. A network share is rejected there (it
/// has no volume GUID, and the lookup fails on the spelling alone without going out to the
/// server — the same premise as [`only_a_pair_on_one_local_volume_is_adjusted`]), which is the
/// point: an SMB share may not keep ACLs at all, so measuring against it would claim something
/// about NTFS that was never measured.
fn validate_second_volume(dir: &Path, reference: &Path) -> Result<(), String> {
    let far =
        acl::volume_of(dir).ok_or_else(|| format!("{} is not on a local volume", dir.display()))?;
    if !far.persists_acls {
        return Err(format!(
            "{} is on a volume that keeps no ACLs",
            dir.display()
        ));
    }
    if !dir.is_dir() {
        return Err(format!("{} is not an existing folder", dir.display()));
    }
    let far_guid = acl::volume_guid_of(dir)
        .ok_or_else(|| format!("{} is not on a local volume", dir.display()))?;
    let near_guid = acl::volume_guid_of(reference)
        .ok_or_else(|| format!("{} is not on a local volume", reference.display()))?;
    if far_guid == near_guid {
        return Err(format!(
            "{} is on the same volume as {}",
            dir.display(),
            reference.display()
        ));
    }
    Ok(())
}

/// The folder on the second volume, or `None` when [`SECOND_VOLUME_VAR`] is not set — then the
/// cross-volume tests are skipped (always in CI). The same-volume tests above run regardless, so
/// the suite never turns green by skipping alone.
///
/// **A variable that is set but points at something unusable panics instead of skipping.** A VHDX
/// is detached when Windows restarts, and a silent skip there would report the cross-volume
/// behavior as verified when nothing was measured.
fn second_volume_root() -> Option<PathBuf> {
    let Some(dir) = std::env::var_os(SECOND_VOLUME_VAR) else {
        eprintln!(
            "skip: {SECOND_VOLUME_VAR} is not set (no second local volume; see tools/mount_test_volume.ps1)"
        );
        return None;
    };
    let dir = PathBuf::from(dir);
    if let Err(e) = validate_second_volume(&dir, &std::env::temp_dir()) {
        panic!("{SECOND_VOLUME_VAR} is set but unusable: {e} (re-run tools/mount_test_volume.ps1)");
    }
    Some(dir)
}

/// [`Fixture`] with the destination moved to the second volume. The source stays under the
/// `TempDir` (the volume of `%TEMP%`).
struct CrossVolumeFixture {
    fx: Fixture,
    _far: TempDir,
    dest: PathBuf,
}

impl CrossVolumeFixture {
    fn new() -> Option<Self> {
        let root = second_volume_root()?;
        let fx = Fixture::new();
        let far = TempDir::new_in(&root).expect("temp dir on the second volume");
        let dest = far.path().join("dest");
        std::fs::create_dir(&dest).expect("dest on the second volume");

        // The same check as `Fixture::new`, on the other volume — its root ACL is not the one of
        // `%TEMP%`, so a mark could be there for a different reason.
        let before = read_security(&dest);
        for sid in [SRC_INHERITED_SID, DEST_INHERITED_SID, EXPLICIT_SID] {
            assert!(
                !before.has(sid),
                "mark SID {sid} was in the DACL on the second volume before planting: {}",
                before.dump()
            );
        }
        grant_inheritable(&dest, DEST_INHERITED_SID);
        Some(CrossVolumeFixture {
            fx,
            _far: far,
            dest,
        })
    }
}

/// The guard of the skip itself: the folder of `%TEMP%`, a missing path and a network path must
/// not be accepted as the second volume. Runs everywhere, so a validation that accepts anything
/// cannot hide behind an environment without a second volume.
///
/// Each case is pinned to **the condition that rejects it** (by the message), so that one check
/// rejecting everything cannot stand in for the others.
#[test]
fn second_volume_validation_rejects_the_same_volume_and_a_missing_path() {
    let temp = TempDir::new().expect("temp dir");
    let rejection = |dir: &Path| {
        validate_second_volume(dir, temp.path()).expect_err(&format!(
            "{} was accepted as the second volume",
            dir.display()
        ))
    };

    let same = rejection(temp.path());
    assert!(same.contains("same volume"), "unexpected reason: {same}");

    let missing = rejection(&temp.path().join("missing"));
    assert!(
        missing.contains("not an existing folder"),
        "unexpected reason: {missing}"
    );

    // Rejected by the volume lookup, which fails on the spelling alone (no network access).
    let network = rejection(Path::new(r"\\nf-1589-no-such-host\share"));
    assert!(
        network.contains("not on a local volume"),
        "unexpected reason: {network}"
    );
}

/// A copy across volumes is the same as on one volume: a new object with **only the
/// destination's inheritance**.
///
/// This is also the ACL of a verified cross-volume move (`verify_after_move`; #2621), which is
/// split into the shell's copy, a comparison and a delete — it goes through the same
/// `transfer_items` with `TransferMode::Copy`.
#[test]
fn cross_volume_copy_applies_destination_inheritance_and_drops_source_aces() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let owner_before = read_security(&src).owner;

    transfer::copy_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy across volumes");

    let after = read_security(&cx.dest.join("a.txt"));
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the destination folder's inheritable ACE is not on the copy: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "the source's inheritable ACE was carried into the copy: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "the source's explicit ACE was carried into the copy: {}",
        after.dump()
    );
    assert_eq!(
        after.owner, owner_before,
        "the owner of the copy differs from the user who performed the operation"
    );
}

/// Copying a private folder across volumes loses the block too, the same as on one volume.
#[test]
fn cross_volume_copy_of_a_protected_folder_loses_the_inheritance_block() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    transfer::copy_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy of a private folder across volumes");

    let after = read_security(&cx.dest.join("private"));
    assert!(
        !after.protected,
        "the inheritance block is kept on the copy: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && !after.has(EXPLICIT_SID),
        "the copy does not have only the destination's inheritance: {}",
        after.dump()
    );
    let child = read_security(&cx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID) && !child.has(EXPLICIT_SID),
        "the child of the copy did not receive the destination's inheritance: {}",
        child.dump()
    );
}

/// **A move across volumes drops the explicit ACEs** — the opposite of
/// [`same_volume_move_carries_explicit_aces_and_reinherits_from_the_destination`]. The shell
/// copies and deletes, so a new object is created at the destination and it gets only the
/// destination's inheritance. "A move keeps the permissions" breaks at the volume boundary.
#[test]
fn cross_volume_move_drops_explicit_aces_unlike_same_volume_move() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let owner_before = read_security(&src).owner;

    transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move across volumes");

    assert!(!src.exists(), "the move left the source behind");
    let after = read_security(&cx.dest.join("a.txt"));
    assert!(
        !after.has(EXPLICIT_SID),
        "the explicit ACE was carried across volumes: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the destination folder's inheritable ACE is not on the moved file: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "the inheritable ACE taken over from the source remains: {}",
        after.dump()
    );
    assert_eq!(
        after.owner, owner_before,
        "the owner of the moved file differs from the user who performed the operation"
    );
}

/// **Moving a private folder across volumes loses the block**, so the destination's inheritance
/// is applied in full — the opposite of
/// [`same_volume_move_keeps_a_protected_folders_inheritance_block`]. Moving a private folder to
/// another drive makes it as readable as a copy would.
#[test]
fn cross_volume_move_of_a_protected_folder_loses_the_inheritance_block() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move of a private folder across volumes");

    assert!(!src.exists(), "the move left the source behind");
    let after = read_security(&cx.dest.join("private"));
    assert!(
        !after.protected,
        "the inheritance block was carried across volumes: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && !after.has(EXPLICIT_SID),
        "the moved folder does not have only the destination's inheritance: {}",
        after.dump()
    );
    let child = read_security(&cx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID) && !child.has(EXPLICIT_SID),
        "the child of the moved folder did not receive the destination's inheritance: {}",
        child.dump()
    );
}

// ------------------------------------------- post-transfer adjustment option (#1583)

/// The route through the adjustment (the substance of `WritableFileSystem::adjust_transfer_acl`).
///
/// **The same order as the job layer** — transfer first, then adjust against the returned
/// [`TransferDest`]. If the adjustment were called alone, `overwrote` and the capture of the
/// actual destination would become artifacts of the test, and the essential premise "apply it
/// to the result of a real transfer" could not be measured.
fn adjust(dests: &[TransferDest], action: &AclAction) -> Vec<AclSnapshot> {
    let (snapshots, result) = acl::adjust_transfer_acl(dests, action);
    result.expect("permission adjustment");
    snapshots
}

/// Choosing **keep the source's permissions** carries the explicit ACEs and the inheritance
/// block into the copy.
///
/// The purpose of this setting is that the result is the exact opposite of the default
/// ([`copy_of_a_protected_folder_loses_the_inheritance_block`]). Copying a private folder into a
/// shared folder does not make its contents readable.
///
/// Even though **nothing below it was touched**, that the children line up too is measured here
/// — it rides on the premise that `SetNamedSecurityInfoW` propagates inheritable ACEs to child
/// objects, so that premise itself is pinned (even if a document says so, if what holds it up is
/// an accident, it disappears the moment the form changes).
#[test]
fn copy_with_preserve_carries_the_explicit_aces_and_the_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy of a private folder");
    adjust(&dests, &AclAction::PreserveFromSource);

    let after = read_security(&fx.dest.join("private"));
    assert!(
        after.protected,
        "the inheritance block was not restored on the copy: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the source's explicit ACE was not carried over: {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "the destination folder's inheritable ACE remains although it was blocked: {}",
        after.dump()
    );

    // Nothing below it was touched even once. This lines up because the OS propagates the
    // inheritable ACEs.
    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        !child.has(DEST_INHERITED_SID),
        "the destination folder's inheritable ACE remains on the child (not propagated): {}",
        child.dump()
    );
    assert!(
        child.has(EXPLICIT_SID) && child.ace(EXPLICIT_SID).unwrap().inherited,
        "the child does not inherit the parent's explicit ACE: {}",
        child.dump()
    );
}

/// "Keeping" an item that is not blocked **attaches the explicit ACE and also leaves the
/// destination's inheritance as it is**.
///
/// The point is that the result differs from a blocked item (the test above), where the
/// destination's inheritance disappears. It also pins that an ACE the source had inherited from
/// its parent does not appear on the copy — but **what holds this up is the OS** (in the
/// mutation check, this stayed green even with the narrowing that drops inherited ACEs removed;
/// `SetNamedSecurityInfoW` discards ACEs that have the inheritance flag). The narrowing is
/// effective in the judgment of "is there anything to adjust", and that is covered by
/// [`an_item_with_nothing_to_adjust_is_left_untouched`].
#[test]
fn copy_with_preserve_does_not_turn_inherited_aces_into_explicit_ones() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let before = read_security(&src);
    assert!(
        before.has(SRC_INHERITED_SID) && before.ace(SRC_INHERITED_SID).unwrap().inherited,
        "the source has no inheritable ACE (the material was not built): {}",
        before.dump()
    );

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");
    adjust(&dests, &AclAction::PreserveFromSource);

    let after = read_security(&fx.dest.join("a.txt"));
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the source's explicit ACE was not carried over: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "even the ACE the source had inherited was carried over: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the destination folder's inheritable ACE is gone although there was no block: {}",
        after.dump()
    );
    assert!(
        !after.protected,
        "the destination is blocked although the source was not blocked: {}",
        after.dump()
    );
}

/// Choosing **re-inherit the move destination's permissions** lifts the block, drops the
/// explicit ACEs and leaves only the move destination's inheritance.
///
/// The exact opposite of the default
/// ([`same_volume_move_keeps_a_protected_folders_inheritance_block`]). When a private folder is
/// moved into a shared folder, the shared side's permissions spread over it.
#[test]
fn move_with_reinherit_drops_the_explicit_aces_and_the_inheritance_block() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move of a private folder");
    adjust(&dests, &AclAction::ReinheritAtDest);

    let after = read_security(&fx.dest.join("private"));
    assert!(
        !after.protected,
        "the inheritance block was not lifted at the move destination: {}",
        after.dump()
    );
    assert!(
        !after.has(EXPLICIT_SID),
        "the explicit ACE remains at the move destination: {}",
        after.dump()
    );
    assert!(
        after.has(DEST_INHERITED_SID) && after.ace(DEST_INHERITED_SID).unwrap().inherited,
        "the move destination folder's inheritable ACE is not attached: {}",
        after.dump()
    );

    let child = read_security(&fx.dest.join("private").join("child.txt"));
    assert!(
        child.has(DEST_INHERITED_SID),
        "the move destination's inheritable ACE was not propagated to the child: {}",
        child.dump()
    );
}

/// The default (do nothing) rewrites not a single byte. This pins exactly that **the transfers
/// of a user who has not touched this setting do not change**.
#[test]
fn the_default_action_writes_nothing() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");
    let before = read_security(&fx.dest.join("private"));
    let snapshots = adjust(&dests, &AclAction::SystemDefault);

    assert!(
        snapshots.is_empty(),
        "a record remains although this is the default"
    );
    let after = read_security(&fx.dest.join("private"));
    assert_eq!(
        after.dump(),
        before.dump(),
        "the DACL was rewritten although this is the default"
    );
    assert_eq!(after.protected, before.protected);
}

/// An item with neither an explicit ACE nor a block is **not written to** (and no record is
/// left). **Both of the forward ones.**
///
/// Writing would give the same DACL result, but the set of items that Undo "writes back while
/// restoring" would swell to everything transferred — including items that were not actually
/// changed. The judgment sits in separate arms for the move side and the copy side, so measuring
/// only one **stays green even if the other arm is removed**.
#[test]
fn an_item_with_nothing_to_adjust_is_left_untouched() {
    let _com = ComScope::new();

    // Move: there is neither an explicit ACE nor a block that was carried over.
    let fx = Fixture::new();
    let src = fx.src_file("plain.txt");
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");
    let snapshots = adjust(&dests, &AclAction::ReinheritAtDest);
    assert!(
        snapshots.is_empty(),
        "move: a record remains although there was nothing to adjust: {snapshots:?}"
    );

    // Copy: the source has neither an explicit ACE nor a block (the destination's inheritance
    // alone is already the desired state).
    let fx = Fixture::new();
    let src = fx.src_file("plain.txt");
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);
    assert!(
        snapshots.is_empty(),
        "copy: a record remains although there was nothing to carry over: {snapshots:?}"
    );
}

/// **An overwritten destination is out of scope.** The permissions of an object that was already
/// there are not rewritten without the user's instruction.
///
/// `overwrote` is a mark that [`transfer`] sets when the shell performed an overwrite, and then
/// the destination is not "something this transfer created". The capture is not made an
/// artifact; it is measured **after really causing an overwrite**.
#[test]
fn an_overwritten_destination_is_left_untouched() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    // Place an existing file of the same name at the destination, then overwrite-copy a source
    // that has an explicit ACE.
    let existing = fx.dest.join("a.txt");
    std::fs::write(&existing, b"existing").expect("existing");
    let before = read_security(&existing);

    let src = fx.src_file("a.txt");
    grant_explicit(&src, EXPLICIT_SID);
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("overwrite copy");
    assert!(
        dests.iter().any(|d| d.overwrote),
        "no overwrite happened (the material was not built): {dests:?}"
    );

    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);

    assert!(
        snapshots.is_empty(),
        "the overwritten destination was recorded"
    );
    let after = read_security(&existing);
    assert!(
        !after.has(EXPLICIT_SID),
        "the source's explicit ACE was carried into the overwritten destination: {}",
        after.dump()
    );
    assert_eq!(
        after.dump(),
        before.dump(),
        "the DACL of the overwritten destination was rewritten"
    );
}

/// **An item whose DACL is NULL is not touched** (even when "keep the source's permissions" is
/// chosen).
///
/// A NULL DACL is the special state "everyone has full access", and its meaning is the exact
/// opposite of a DACL with 0 ACEs (nobody can get in). Only a sequence of ACEs can be carried
/// over, so if it fell to "write a DACL with 0 ACEs with the block" just because the block is
/// set, **nobody could open the copy of an item that was wide open**. If it is left untouched,
/// it simply remains in Windows' default handling.
///
/// **Only this test does not go through a real transfer.** If a folder with a NULL DACL is
/// queued into `IFileOperation`, the shell waits for a confirmation in a process that cannot
/// show a window and **never returns** (measured: it stopped for more than 60 seconds). What we
/// want to measure is the adjustment side's decision, so the transfer's results
/// ([`TransferDest`]) are built and only the adjustment is run.
#[test]
fn an_item_with_a_null_dacl_is_left_untouched() {
    let fx = Fixture::new();
    let src = fx.src_dir("nulldacl");
    set_null_dacl(&src);
    let before = read_security(&src);
    assert!(
        before.protected && before.aces.is_empty(),
        "could not build the NULL DACL material: {}",
        before.dump()
    );

    // The destination corresponds to "a folder a copy has just created, holding only the
    // destination's inheritance".
    let dest = fx.dest.join("nulldacl");
    std::fs::create_dir(&dest).expect("dest dir");
    let dest_before = read_security(&dest);
    assert!(
        dest_before.has(DEST_INHERITED_SID),
        "the destination did not receive inheritance (the material was not built): {}",
        dest_before.dump()
    );

    let dests = vec![TransferDest {
        src: src.clone(),
        dest: dest.clone(),
        overwrote: false,
    }];
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);

    assert!(
        snapshots.is_empty(),
        "the item with a NULL DACL was rewritten"
    );
    let after = read_security(&dest);
    assert_eq!(
        after.dump(),
        dest_before.dump(),
        "the destination's DACL was rewritten"
    );
    assert!(
        !after.protected,
        "the destination is blocked: {}",
        after.dump()
    );
}

/// Adjustment is done only **between local volumes that keep permissions** (PR #1823 review P2,
/// widened from "the same volume" in #2968).
///
/// If only "does the destination preserve permissions" were looked at, an **SMB share backed by
/// NTFS** would slip through — both the setting's description and the
/// [specification](../../../docs/dev/specs/operations/commands.md) promise "only between local
/// folders", so a pair outside that is not touched. Two different local volumes are in scope:
/// a copy there lands with only the destination's inheritance (measured in #1589), which is exactly
/// what `"preserve"` is chosen to undo.
///
/// **The judgment itself** ([`acl::pair_is_adjustable`]) is measured here, so that accepting
/// different volumes is covered even where no second local volume exists (CI). The sides that go
/// through real paths are [`only_a_pair_on_one_local_volume_is_adjusted`] (the network) and
/// [`a_pair_across_two_local_volumes_is_adjusted`] (a second volume, when one is attached).
#[test]
fn the_pair_rule_requires_two_local_volumes_that_keep_permissions() {
    let ntfs = acl::Volume {
        persists_acls: true,
    };
    let fat = acl::Volume {
        persists_acls: false,
    };

    assert!(
        acl::pair_is_adjustable(Some(&ntfs), Some(&ntfs)),
        "two local volumes that keep permissions are out of scope"
    );
    assert!(
        !acl::pair_is_adjustable(Some(&ntfs), Some(&fat)),
        "a destination that does not preserve permissions is in scope"
    );
    assert!(
        !acl::pair_is_adjustable(Some(&fat), Some(&ntfs)),
        "a source that does not preserve permissions is in scope"
    );
    // If either side could not be looked up (a path on the network), it is out of scope.
    assert!(!acl::pair_is_adjustable(None, Some(&ntfs)));
    assert!(!acl::pair_is_adjustable(Some(&ntfs), None));
    assert!(!acl::pair_is_adjustable(None, None));
}

/// The side that goes through real paths, measured on the **network side** so that it runs
/// everywhere (two local volumes are [`a_pair_across_two_local_volumes_is_adjusted`]). A UNC
/// path has no volume GUID, so the judgment holds even for a share
/// that does not exist (`GetVolumeNameForVolumeMountPointW` fails on the spelling alone and
/// never goes out to the server).
#[test]
fn only_a_pair_on_one_local_volume_is_adjusted() {
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    // The same volume (under the TempDir) is in scope.
    assert!(
        acl::is_adjustable_pair(&src, &fx.dest),
        "the same local volume is out of scope"
    );

    // Whichever of the source and the destination is on the network, it is out of scope.
    let unc = Path::new(r"\\nf-1583-no-such-host\share\dir");
    assert!(
        !acl::is_adjustable_pair(&src, unc),
        "a destination on the network is in scope"
    );
    assert!(
        !acl::is_adjustable_pair(unc, &fx.dest),
        "a source on the network is in scope"
    );

    // Even when the adjustment is actually run, a pair that is out of scope is not written to,
    // not even by a single byte.
    let before = read_security(&src);
    let dests = vec![TransferDest {
        src: src.clone(),
        dest: unc.to_path_buf(),
        overwrote: false,
    }];
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);
    assert!(
        snapshots.is_empty(),
        "a pair that is out of scope was recorded"
    );
    assert_eq!(
        read_security(&src).dump(),
        before.dump(),
        "the source's DACL was touched although the pair is out of scope"
    );
}

/// The real-path side of accepting two **different local volumes** (#2968): `"preserve"` gives a
/// private folder copied to another drive its block and its explicit ACE back — the exact opposite
/// of [`cross_volume_copy_of_a_protected_folder_loses_the_inheritance_block`].
#[test]
fn a_pair_across_two_local_volumes_is_adjusted() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    assert!(
        acl::is_adjustable_pair(&src, &cx.dest),
        "a pair across two local volumes is out of scope"
    );
    assert!(
        acl::is_adjustable_pair(&cx.dest, &src),
        "a pair across two local volumes is out of scope (reverse direction)"
    );

    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy across volumes");
    let snapshots = adjust(&dests, &AclAction::PreserveFromSource);
    assert_eq!(
        snapshots.len(),
        1,
        "the adjusted copy across volumes was not recorded"
    );

    let after = read_security(&cx.dest.join("private"));
    assert!(
        after.protected,
        "the inheritance block was not restored on the copy across volumes: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the source's explicit ACE was not carried across volumes: {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "the destination folder's inheritable ACE remains although it was blocked: {}",
        after.dump()
    );
    let child = read_security(&cx.dest.join("private").join("child.txt"));
    assert!(
        !child.has(DEST_INHERITED_SID) && child.has(EXPLICIT_SID),
        "the child of the copy across volumes did not follow the restored DACL: {}",
        child.dump()
    );
}

/// `"reinherit"` on a move across volumes **writes nothing and records nothing** (#2968). The
/// shell already landed the item with only the destination's inheritance, so there is nothing to
/// drop — and a recorded snapshot would make Undo write a DACL back for no reason.
#[test]
fn cross_volume_move_with_reinherit_records_nothing() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);
    // The pair passes the rule, so what is pinned below is the no-op of `ReinheritAtDest` itself
    // (before #2968 the rule alone skipped it, and this test would pass for that reason).
    assert!(
        acl::is_adjustable_pair(&src, &cx.dest),
        "a pair across two local volumes is out of scope"
    );

    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move across volumes");
    let moved = cx.dest.join("private");
    let before = read_security(&moved);
    let snapshots = adjust(&dests, &AclAction::ReinheritAtDest);
    assert!(
        snapshots.is_empty(),
        "a move across volumes with nothing to drop was recorded"
    );
    assert_eq!(
        read_security(&moved).dump(),
        before.dump(),
        "the moved folder's DACL was rewritten although there was nothing to drop"
    );
}

/// A destination longer than `MAX_PATH` (260) can still be adjusted (the same family as #1327).
///
/// The API that reads and writes permissions is a **file API**, so the path must be passed with
/// `\\?\`. With the bare conversion, "the transfer succeeded but adjusting the permissions
/// failed" appears only in deep hierarchies — the places where the symptom appears are limited,
/// and the transfer itself goes through, so it is hard to notice.
///
/// The material is built on the short-path side (`icacls` cannot handle long paths). What is
/// measured here is **whether a long destination can be addressed**, which is seen by it not
/// becoming `AclNotAdjusted` and by 1 record being returned.
///
/// **This check alone cannot tell whether the conversion is present** (the same circumstances as
/// the head of `long_path_tests.rs`). The `longPathAware` manifest takes effect as the logical
/// AND with the OS-side registry, so on a machine where the registry value is 1, this stays
/// green even if the `\\?\` conversion is removed — that is what actually happened by
/// measurement. The gatekeeper for the conversion itself is the unit tests of
/// [`crate::infrastructure::win32_path`]; these tests check that the real route is connected.
#[test]
fn a_destination_longer_than_max_path_can_still_be_adjusted() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let deep = crate::tests::long_paths::deep_dir(&fx.dest);
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &deep,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy to a long destination");
    assert_eq!(
        dests.len(),
        1,
        "could not capture the destination: {dests:?}"
    );
    assert!(
        dests[0].dest.as_os_str().len() > 260,
        "the destination is not long (the material was not built): {:?}",
        dests[0].dest
    );

    let (snapshots, result) = acl::adjust_transfer_acl(&dests, &AclAction::PreserveFromSource);
    assert!(
        result.is_ok(),
        "could not adjust the permissions of a long destination: {result:?}"
    );
    assert_eq!(
        snapshots.len(),
        1,
        "no record of the long destination remains"
    );
}

/// Undo of a move **writes the pre-adjustment permissions back to the restore destination**.
///
/// A move re-attaches the same object, so the return transfer alone does not bring the
/// permissions back — the operation that was supposed to be undone would leave "the private
/// folder's block still lifted". The write-back follows the record made at the forward time.
#[test]
fn undoing_a_reinherited_move_puts_the_permissions_back() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);
    let before = read_security(&src);

    // The forward move + re-inheritance.
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");
    let snapshots = adjust(&dests, &AclAction::ReinheritAtDest);
    assert_eq!(
        snapshots.len(),
        1,
        "there is not exactly 1 adjustment record: {snapshots:?}"
    );
    assert_eq!(
        snapshots[0].path, src,
        "the write-back destination of the record is not the source"
    );

    // Undo's return transfer + write-back.
    let moved = fx.dest.join("private");
    let back = transfer::move_items(
        std::slice::from_ref(&moved),
        &fx.src,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("return transfer");
    adjust(&back, &AclAction::Restore(snapshots));

    let after = read_security(&src);
    assert!(
        after.protected,
        "the inheritance block was not restored although it was put back: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the explicit ACE was not restored although it was put back: {}",
        after.dump()
    );
    assert!(
        !after.has(SRC_INHERITED_SID),
        "the source folder's inheritable ACE is attached although the block was put back: {}",
        after.dump()
    );
    assert_eq!(
        after.protected, before.protected,
        "the block state differs from before the transfer"
    );
}

/// The access rights of one item are not written to its case variant (#3387).
///
/// `A.txt` moved back without a record of its own (it had no access rights to restore), while the
/// record holds `a.txt`, which stayed behind or came back separately.
///
/// Fails when: the snapshot is looked up by the folded key alone.
#[test]
fn restore_does_not_write_to_a_case_variant() {
    use crate::infrastructure::local_filesystem::query::set_case_sensitive;
    let _com = ComScope::new();
    let fx = Fixture::new();
    if !set_case_sensitive(&fx.src, true) {
        eprintln!("skipped: cannot set the case-sensitive attribute here");
        return;
    }
    let lower = fx.src_file("a.txt");
    let upper = fx.src_file("A.txt");
    let landed = |path: &Path| TransferDest {
        src: fx.dest.join("moved.txt"),
        dest: path.to_path_buf(),
        overwrote: false,
    };
    let record = || {
        vec![AclSnapshot {
            path: lower.clone(),
            // A valid ACL without entries, so that a wrong match would really be written.
            acl: vec![0x0008_0002, 0],
            protected: true,
        }]
    };

    for present in [true, false] {
        if !present {
            std::fs::remove_file(&lower).expect("remove a.txt");
        }
        adjust(&[landed(&upper)], &AclAction::Restore(record()));
        let after = read_security(&upper);
        assert!(
            !after.protected,
            "a.txt present: {present}: {}",
            after.dump()
        );
    }
}

/// The access rights come back when the record spells the same file in another case.
///
/// Fails when: only an identical spelling is accepted (or the identity of the file is never equal),
/// so a move out of a folder typed in another case silently loses them on Undo.
#[test]
fn restore_accepts_another_spelling_of_the_same_file() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let file = fx.src_file("a.txt");
    let record = vec![AclSnapshot {
        path: fx.src.with_file_name("SRC").join("A.TXT"),
        acl: vec![0x0008_0002, 0],
        protected: true,
    }];
    let landed = TransferDest {
        src: fx.dest.join("a.txt"),
        dest: file.clone(),
        overwrote: false,
    };

    adjust(&[landed], &AclAction::Restore(record));

    let after = read_security(&file);
    assert!(after.protected, "{}", after.dump());
}

/// The write-back touches only **the items this return transfer actually moved**.
///
/// If it went to write at a path that is only on the record's side (for example, an item the
/// return transfer missed), it would rewrite the permissions of a different real item that is
/// there now.
#[test]
fn restore_only_touches_what_this_transfer_moved() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    // Place at the restore destination a file unrelated to this transfer.
    let bystander = fx.src.join("bystander.txt");
    std::fs::write(&bystander, b"payload").expect("bystander");
    let before = read_security(&bystander);

    let src = fx.src_file("moved.txt");
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");
    assert_eq!(dests.len(), 1);
    let moved = fx.dest.join("moved.txt");
    let back = transfer::move_items(
        std::slice::from_ref(&moved),
        &fx.src,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("return transfer");

    // The record names the "bystander", but the return transfer did not move it.
    let forged = vec![AclSnapshot {
        path: bystander.clone(),
        acl: Vec::new(),
        protected: true,
    }];
    let snapshots = adjust(&back, &AclAction::Restore(forged));

    assert!(snapshots.is_empty(), "the write-back was recorded");
    let after = read_security(&bystander);
    assert!(
        !after.protected,
        "rewrote the block of an item this transfer did not move: {}",
        after.dump()
    );
    assert_eq!(
        after.dump(),
        before.dump(),
        "rewrote the DACL of an item this transfer did not move"
    );
}

// ------------------------------------------- move_acl = "preserve" across drives (#2970)

/// Asserts that a private folder with an explicit ACE that was moved across volumes with
/// `move_acl = "preserve"` has the source's block and explicit ACE and **not** the destination's
/// inheritance, children included.
fn assert_private_folder_carried(moved: &Path) {
    let after = read_security(moved);
    assert!(
        after.protected,
        "the inheritance block was not carried across volumes: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the source's explicit ACE was not carried across volumes: {}",
        after.dump()
    );
    assert!(
        !after.has(DEST_INHERITED_SID),
        "the destination's inheritable ACE remains although the block was carried: {}",
        after.dump()
    );
    let child = read_security(&moved.join("child.txt"));
    assert!(
        !child.has(DEST_INHERITED_SID),
        "the destination's inheritable ACE remains on the child: {}",
        child.dump()
    );
    assert!(
        child.has(EXPLICIT_SID) && child.ace(EXPLICIT_SID).unwrap().inherited,
        "the child does not follow the restored DACL: {}",
        child.dump()
    );
}

/// Within one volume the OS re-parents the same object with its DACL, so nothing is captured —
/// **writing there would be redundant at best** (and would copy the DACL twice).
#[test]
fn same_volume_move_with_preserve_captures_nothing() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &fx.dest, false);
    assert!(
        captured.snapshots.is_empty() && captured.unreadable.is_empty(),
        "a same-volume source was captured: {captured:?}"
    );
}

/// A verified move copies **every** item once one of them is on another volume
/// (`move_rewrites_data`), so a same-volume item is copied then deleted and loses its DACL like
/// the rest: with `copies == true` it is captured and carried. Guards a mixed batch whose
/// same-volume items fell back to the destination's inheritance only.
#[test]
fn same_volume_item_of_a_verified_move_is_captured_and_keeps_its_dacl() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &fx.dest, true);
    assert_eq!(captured.snapshots.len(), 1, "capture: {captured:?}");
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy");
    adjust(&dests, &AclAction::Carry(captured));
    std::fs::remove_dir_all(&src).expect("remove the source after the copy");

    assert_private_folder_carried(&fx.dest.join("private"));
}

/// A source with neither an explicit ACE nor a block has nothing to carry: the destination's
/// inheritance is already the desired state, so it is not captured (and not written later).
#[test]
fn capture_skips_a_source_with_nothing_to_carry() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("plain");

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &cx.dest, false);
    assert!(
        captured.snapshots.is_empty() && captured.unreadable.is_empty(),
        "a source with nothing to carry was captured: {captured:?}"
    );
}

/// **The shell's own move across volumes** (the default `verify_after_move = false`): the source
/// is gone once it returns, so the DACL is captured before the transfer and written afterwards.
/// The order is the same as in the job layer: capture -> transfer -> adjust(`Carry`).
#[test]
fn cross_volume_move_with_preserve_keeps_the_block_and_explicit_aces() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &cx.dest, false);
    assert_eq!(captured.snapshots.len(), 1, "capture: {captured:?}");

    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move across volumes");
    assert!(!src.exists(), "the move left the source behind");
    let snapshots = adjust(&dests, &AclAction::Carry(captured));

    assert_private_folder_carried(&cx.dest.join("private"));
    assert_eq!(snapshots.len(), 1, "record: {snapshots:?}");
    assert_eq!(
        snapshots[0].path, src,
        "the record does not point at the source"
    );
    assert!(snapshots[0].protected, "the record lost the block");
}

/// **A verified move** (copy -> adjust -> check -> delete the source): the same result, in the
/// order the verified route uses.
#[test]
fn cross_volume_verified_move_with_preserve_keeps_the_dacl() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &cx.dest, true);
    let dests = transfer::copy_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("copy across volumes");
    let snapshots = adjust(&dests, &AclAction::Carry(captured));
    std::fs::remove_dir_all(&src).expect("remove the source after the copy");

    assert_private_folder_carried(&cx.dest.join("private"));
    assert_eq!(snapshots.len(), 1, "record: {snapshots:?}");
    assert_eq!(snapshots[0].path, src);
}

/// Undo of the move writes **the source's original DACL** back at the source. The record of the
/// forward adjustment is the captured snapshot; if it were the destination's state from before
/// the adjustment (only the destination's inheritance), the explicit ACE would not come back.
#[test]
fn cross_volume_preserve_move_undo_restores_the_original_dacl() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &cx.dest, false);
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move across volumes");
    let snapshots = adjust(&dests, &AclAction::Carry(captured));
    assert_eq!(snapshots.len(), 1, "record: {snapshots:?}");

    let moved = cx.dest.join("private");
    let back = transfer::move_items(
        std::slice::from_ref(&moved),
        &cx.fx.src,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("return transfer across volumes");
    adjust(&back, &AclAction::Restore(snapshots));

    let after = read_security(&src);
    assert!(
        after.protected,
        "the block was not restored at the source: {}",
        after.dump()
    );
    assert!(
        after.has(EXPLICIT_SID) && !after.ace(EXPLICIT_SID).unwrap().inherited,
        "the explicit ACE was not restored at the source: {}",
        after.dump()
    );
}

/// Moving into a destination folder of the same name merges into it: that folder is an existing
/// object, not something this transfer created, so **its DACL is not rewritten** (`overwrote`).
#[test]
fn cross_volume_move_into_an_existing_folder_is_not_adjusted() {
    let _com = ComScope::new();
    let Some(cx) = CrossVolumeFixture::new() else {
        return;
    };
    let existing = cx.dest.join("private");
    std::fs::create_dir(&existing).expect("existing destination folder");
    let before = read_security(&existing);

    let src = cx.fx.src_dir("private");
    grant_explicit(&src, EXPLICIT_SID);
    make_private(&src);

    let captured = acl::capture_transfer_acl(std::slice::from_ref(&src), &cx.dest, false);
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &cx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move into an existing folder");
    assert!(
        dests.iter().all(|d| d.overwrote),
        "the merge was not reported as an overwrite: {dests:?}"
    );
    let snapshots = adjust(&dests, &AclAction::Carry(captured));

    assert!(snapshots.is_empty(), "the existing folder was recorded");
    assert_eq!(
        read_security(&existing).dump(),
        before.dump(),
        "the DACL of the existing destination folder was rewritten"
    );
}

/// A source whose DACL could not be read at capture time is **reported together with** the
/// destinations that could not be written, as the one `AclNotAdjusted` (#2970). The capture does
/// not raise its own error: if it did, the second error would have to be glued to the first (the
/// names are assembled in one place only) or would hide the write failures.
///
/// Same-volume items are enough here: `adjust_transfer_acl` only looks at what the capture handed
/// over, and the first item stands for "unreadable" while the second has nothing to carry.
#[test]
fn carry_reports_an_unreadable_source_together_with_write_failures() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let first = fx.src_dir("unreadable_one");
    let second = fx.src_dir("fine_two");
    let srcs = [first.clone(), second.clone()];
    let dests = transfer::move_items(
        &srcs,
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");

    let carry = AclCarry {
        snapshots: Vec::new(),
        unreadable: vec![first.clone()],
    };
    let (snapshots, result) = acl::adjust_transfer_acl(&dests, &AclAction::Carry(carry));

    assert!(snapshots.is_empty(), "record: {snapshots:?}");
    let Err(AppError::AclNotAdjusted(names)) = result else {
        panic!("the unreadable source was not reported: {result:?}");
    };
    assert!(
        names.contains("unreadable_one"),
        "the unreadable item is missing from the names: {names}"
    );
    assert!(
        !names.contains("fine_two"),
        "an item with nothing wrong was reported: {names}"
    );
}

/// `TransferDest::src` is the spelling that `transfer.rs` passed through `normalize_path_buf`, so
/// a captured snapshot whose path is spelled differently (here with a `..`, which `Path` equality
/// does not fold) must still be matched by its normalized form. Matching the raw spelling would
/// silently skip the item.
#[test]
fn carry_matches_the_normalized_source_spelling() {
    let _com = ComScope::new();
    let fx = Fixture::new();
    let src = fx.src_dir("private");
    let dests = transfer::move_items(
        std::slice::from_ref(&src),
        &fx.dest,
        None,
        None,
        None,
        transfer::ConflictHandling::PREAPPROVED,
    )
    .expect("move");

    // An empty, unprotected DACL (header only): harmless to write, valid for the writer.
    let weird = fx.src.join("sub").join("..").join("private");
    assert_ne!(weird, src, "the spelling did not differ before normalizing");
    let carry = AclCarry {
        snapshots: vec![AclSnapshot {
            path: weird,
            acl: vec![0x0008_0002, 0],
            protected: false,
        }],
        unreadable: Vec::new(),
    };
    let snapshots = adjust(&dests, &AclAction::Carry(carry));

    assert_eq!(
        snapshots.len(),
        1,
        "a differently spelled capture was not matched: {snapshots:?}"
    );
}
